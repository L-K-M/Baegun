use crate::errors::{BaegunError, Result};
use crate::models::{PageProgressionDirection, RenderedBook};
use crate::output::AtomicOutput;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use zip::write::FileOptions;
use zip::{CompressionMethod, ZipWriter};

pub(crate) fn package_and_publish<T, V, P>(
    book: &RenderedBook,
    output_path: &Path,
    validate: V,
    before_publish: P,
) -> Result<T>
where
    V: FnOnce(&Path) -> Result<T>,
    P: FnOnce() -> Result<()>,
{
    let mut output = AtomicOutput::create(output_path)?;
    write_epub(book, output.file_mut())?;
    output.sync()?;
    let validation = validate(output.path())?;
    before_publish()?;
    output.publish()?;
    Ok(validation)
}

fn write_epub(book: &RenderedBook, file: &mut File) -> Result<()> {
    let mut zip = ZipWriter::new(file);
    let stored = FileOptions::default().compression_method(CompressionMethod::Stored);
    let deflated = FileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("mimetype", stored)
        .map_err(zip_error("mimetype"))?;
    zip.write_all(b"application/epub+zip")
        .map_err(io_error("mimetype"))?;

    zip.start_file("META-INF/container.xml", deflated)
        .map_err(zip_error("META-INF/container.xml"))?;
    zip.write_all(container_xml().as_bytes())
        .map_err(io_error("META-INF/container.xml"))?;

    zip.start_file("OEBPS/styles/book.css", deflated)
        .map_err(zip_error("OEBPS/styles/book.css"))?;
    zip.write_all(book_css().as_bytes())
        .map_err(io_error("OEBPS/styles/book.css"))?;

    zip.start_file("OEBPS/nav.xhtml", deflated)
        .map_err(zip_error("OEBPS/nav.xhtml"))?;
    zip.write_all(build_nav_xhtml(book).as_bytes())
        .map_err(io_error("OEBPS/nav.xhtml"))?;

    zip.start_file("OEBPS/content.opf", deflated)
        .map_err(zip_error("OEBPS/content.opf"))?;
    zip.write_all(build_content_opf(book).as_bytes())
        .map_err(io_error("OEBPS/content.opf"))?;

    if let Some(cover_image) = book.cover_image.as_ref().filter(|_| !book.fixed_layout) {
        zip.start_file("OEBPS/text/cover.xhtml", deflated)
            .map_err(zip_error("OEBPS/text/cover.xhtml"))?;
        zip.write_all(build_cover_xhtml(book, cover_image).as_bytes())
            .map_err(io_error("OEBPS/text/cover.xhtml"))?;
    }

    for chapter in &book.chapters {
        let zip_path = format!("OEBPS/text/{}", chapter.file_name);
        zip.start_file(&zip_path, deflated)
            .map_err(zip_error(&zip_path))?;
        zip.write_all(chapter.xhtml.as_bytes())
            .map_err(io_error(&zip_path))?;
    }

    for image in &book.images {
        let zip_path = format!("OEBPS/images/{}", image.file_name);
        let options = if matches!(
            image.media_type.as_str(),
            "image/jpeg" | "image/png" | "image/gif" | "image/webp"
        ) {
            stored
        } else {
            deflated
        };
        zip.start_file(&zip_path, options)
            .map_err(zip_error(&zip_path))?;
        zip.write_all(&image.bytes).map_err(io_error(&zip_path))?;
    }

    zip.finish().map_err(|error| {
        BaegunError::epub(format!("Failed finalizing EPUB zip stream: {error}"))
    })?;

    Ok(())
}

fn container_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#
}

fn build_nav_xhtml(book: &RenderedBook) -> String {
    let mut items = String::new();
    for chapter in &book.chapters {
        items.push_str(&format!(
            "      <li><a href=\"text/{}\">{}</a></li>\n",
            chapter.file_name,
            xml_escape(&chapter.title)
        ));
    }

    let page_list = if book.fixed_layout {
        format!(
            "    <nav epub:type=\"page-list\" id=\"page-list\">\n      <h2>Pages</h2>\n      <ol>\n{}      </ol>\n    </nav>\n",
            items
        )
    } else {
        String::new()
    };

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>Contents</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\" />\n  </head>\n  <body>\n    <nav epub:type=\"toc\" id=\"toc\">\n      <h1>Contents</h1>\n      <ol>\n{}      </ol>\n    </nav>\n{}  </body>\n</html>\n",
        xml_escape(&book.language),
        items,
        page_list,
    )
}

fn build_cover_xhtml(book: &RenderedBook, cover_image: &str) -> String {
    let escaped_title = xml_escape(&book.title);
    let escaped_lang = xml_escape(&book.language);
    let escaped_src = xml_escape(&format!("../images/{cover_image}"));

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{escaped_lang}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>{escaped_title}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"cover-page\">\n    <section class=\"cover-frame\">\n      <img src=\"{escaped_src}\" alt=\"{escaped_title}\" />\n    </section>\n  </body>\n</html>\n"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageSpread {
    Left,
    Right,
    Center,
}

impl PageSpread {
    const fn property(self) -> &'static str {
        match self {
            Self::Left => "page-spread-left",
            Self::Right => "page-spread-right",
            Self::Center => "rendition:page-spread-center",
        }
    }
}

fn fixed_layout_spreads(book: &RenderedBook) -> Vec<PageSpread> {
    if !book.fixed_layout || book.chapters.is_empty() {
        return Vec::new();
    }
    let dimensions = book
        .chapters
        .iter()
        .map(|chapter| chapter_viewport(&chapter.xhtml))
        .collect::<Vec<_>>();
    let normal = dimensions
        .iter()
        .filter_map(|value| *value)
        .filter(|(width, height)| *width > 0 && *height > 0)
        .collect::<Vec<_>>();
    if normal.is_empty() {
        return Vec::new();
    }
    let mut aspects = normal
        .iter()
        .map(|(width, height)| *width as f32 / *height as f32)
        .collect::<Vec<_>>();
    aspects.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let median_aspect = aspects[aspects.len() / 2];
    let mut widths = normal.iter().map(|(width, _)| *width).collect::<Vec<_>>();
    widths.sort_unstable();
    let median_width = widths[widths.len() / 2];

    let start_left = book.page_progression_direction == PageProgressionDirection::RightToLeft;
    let mut spreads = Vec::with_capacity(book.chapters.len());
    let mut next_left = start_left;
    for dimension in dimensions {
        let is_spread = dimension.is_some_and(|(width, height)| {
            if normal.len() < 3 {
                return false;
            }
            let aspect = width as f32 / height as f32;
            aspect >= median_aspect * 1.75 && width >= median_width.saturating_mul(3) / 2
        });
        if is_spread {
            spreads.push(PageSpread::Center);
            next_left = !start_left;
            continue;
        }
        let side = if next_left {
            PageSpread::Left
        } else {
            PageSpread::Right
        };
        next_left = !next_left;
        spreads.push(side);
    }
    spreads
}

fn chapter_viewport(xhtml: &str) -> Option<(u32, u32)> {
    let marker = "name=\"viewport\" content=\"width=";
    let start = xhtml.find(marker)? + marker.len();
    let rest = &xhtml[start..];
    let width_end = rest.find(',')?;
    let width = rest[..width_end].trim().parse::<u32>().ok()?;
    let after_width = &rest[width_end + 1..];
    let height_start = after_width.find("height=")? + "height=".len();
    let after_height = &after_width[height_start..];
    let height_end = after_height.find('"')?;
    let height = after_height[..height_end].trim().parse::<u32>().ok()?;
    Some((width, height))
}

fn build_content_opf(book: &RenderedBook) -> String {
    let mut manifest = String::from(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n    <item id=\"css\" href=\"styles/book.css\" media-type=\"text/css\"/>\n",
    );
    let mut spine = String::new();
    let spreads = fixed_layout_spreads(book);

    if book.cover_image.is_some() && !book.fixed_layout {
        manifest.push_str(
            "    <item id=\"cover\" href=\"text/cover.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
        );
        spine.push_str("    <itemref idref=\"cover\"/>\n");
    }

    for (index, chapter) in book.chapters.iter().enumerate() {
        manifest.push_str(&format!(
            "    <item id=\"{}\" href=\"text/{}\" media-type=\"application/xhtml+xml\"/>\n",
            chapter.id, chapter.file_name
        ));
        let property = spreads
            .get(index)
            .map(|spread| format!(" properties=\"{}\"", spread.property()))
            .unwrap_or_default();
        spine.push_str(&format!(
            "    <itemref idref=\"{}\"{}/>\n",
            chapter.id, property
        ));
    }

    for (index, image) in book.images.iter().enumerate() {
        let properties = if book.cover_image.as_deref() == Some(image.file_name.as_str()) {
            " properties=\"cover-image\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "    <item id=\"img-{:04}\" href=\"images/{}\" media-type=\"{}\"{}/>\n",
            index + 1,
            image.file_name,
            image.media_type,
            properties
        ));
    }

    let author_meta = book
        .author
        .as_ref()
        .map(|author| format!("    <dc:creator>{}</dc:creator>\n", xml_escape(author)))
        .unwrap_or_default();
    let publisher_meta = book
        .publisher
        .as_ref()
        .map(|publisher| {
            format!(
                "    <dc:publisher>{}</dc:publisher>\n",
                xml_escape(publisher)
            )
        })
        .unwrap_or_default();
    let description_meta = book
        .description
        .as_ref()
        .map(|description| {
            format!(
                "    <dc:description>{}</dc:description>\n",
                xml_escape(description)
            )
        })
        .unwrap_or_default();
    let subject_meta = book
        .subjects
        .iter()
        .map(|subject| format!("    <dc:subject>{}</dc:subject>\n", xml_escape(subject)))
        .collect::<String>();

    // EPUB 3 requires exactly one `dcterms:modified` last-modified property in the
    // package metadata; omitting it makes the package invalid (epubcheck RSC-005).
    let modified_meta = format!(
        "    <meta property=\"dcterms:modified\">{}</meta>\n",
        current_utc_timestamp()
    );
    let rendition_meta = if book.fixed_layout {
        String::from(
            "    <meta property=\"rendition:layout\">pre-paginated</meta>\n    <meta property=\"rendition:orientation\">auto</meta>\n    <meta property=\"rendition:spread\">auto</meta>\n",
        )
    } else {
        String::new()
    };
    let package_prefix = if book.fixed_layout {
        " prefix=\"rendition: http://www.idpf.org/vocab/rendition/#\""
    } else {
        ""
    };
    let spine_direction = if book.fixed_layout {
        format!(
            " page-progression-direction=\"{}\"",
            book.page_progression_direction.as_str()
        )
    } else {
        String::new()
    };

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"bookid\" version=\"3.0\"{}>\n  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n    <dc:identifier id=\"bookid\">urn:sha256:{}</dc:identifier>\n    <dc:title>{}</dc:title>\n{}    <dc:language>{}</dc:language>\n{}{}{}{}{}  </metadata>\n  <manifest>\n{}  </manifest>\n  <spine{}>\n{}  </spine>\n</package>\n",
        package_prefix,
        xml_escape(&book.source_hash),
        xml_escape(&book.title),
        author_meta,
        xml_escape(&book.language),
        publisher_meta,
        description_meta,
        subject_meta,
        modified_meta,
        rendition_meta,
        manifest,
        spine_direction,
        spine,
    )
}

fn current_utc_timestamp() -> String {
    // EPUB 3 expects an xsd:dateTime in UTC with whole seconds, e.g. 2024-01-02T03:04:05Z.
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn book_css() -> &'static str {
    r#"body {
  font-family: Georgia, "Times New Roman", serif;
  line-height: 1.5;
  margin: 0;
  padding: 1rem;
}

h1, h2, h3, h4, h5, h6 {
  line-height: 1.2;
  margin-top: 1.3em;
  margin-bottom: 0.6em;
}

h1 { font-size: 1.8rem; }
h2 { font-size: 1.5rem; }
h3 { font-size: 1.25rem; }

img {
  max-width: 100%;
  height: auto;
}

body.cover-page {
  margin: 0;
  padding: 0;
  text-align: center;
}

.cover-frame {
  margin: 0;
  padding: 0;
}

.cover-frame img {
  display: block;
  width: 100%;
  height: auto;
}

.fixed-layout,
.fixed-layout body.comic-page {
  margin: 0;
  padding: 0;
  width: 100%;
  height: 100%;
  overflow: hidden;
}

.comic-frame {
  margin: 0;
  padding: 0;
  width: 100%;
  height: 100%;
}

.comic-frame img {
  display: block;
  width: 100%;
  height: 100%;
  max-width: none;
  object-fit: contain;
}

table {
  border-collapse: collapse;
  width: 100%;
  margin: 1rem 0;
}

th, td {
  border: 1px solid #666;
  padding: 0.35rem 0.45rem;
  vertical-align: top;
}

aside.callout {
  border-left: 3px solid #666;
  background: #f5f5f5;
  padding: 0.6rem 0.8rem;
  margin: 0.9rem 0;
}
"#
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn zip_error(path: &str) -> impl Fn(zip::result::ZipError) -> BaegunError + '_ {
    move |error| BaegunError::epub(format!("Failed writing zip entry '{path}': {error}"))
}

fn io_error(path: &str) -> impl Fn(std::io::Error) -> BaegunError + '_ {
    move |error| BaegunError::epub(format!("Failed writing '{path}': {error}"))
}

#[cfg(test)]
mod tests {
    use super::{build_content_opf, package_and_publish};
    use crate::errors::{BaegunError, ErrorKind, Result};
    use crate::models::{PageProgressionDirection, RenderedBook, RenderedChapter};
    use crate::output::{ensure_destination_is_distinct, open_source_distinct_from_destination};
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::path::Path;
    use zip::ZipArchive;

    fn sample_book() -> RenderedBook {
        RenderedBook {
            title: "Example".to_string(),
            author: None,
            language: "en".to_string(),
            publisher: None,
            description: None,
            subjects: Vec::new(),
            source_hash: "abc123".to_string(),
            chapters: vec![RenderedChapter {
                id: "chapter-001".to_string(),
                title: "One".to_string(),
                file_name: "chapter-001-one.xhtml".to_string(),
                markdown: "Body".to_string(),
                xhtml: "<html/>".to_string(),
            }],
            images: Vec::new(),
            cover_image: None,
            fixed_layout: false,
            page_progression_direction: PageProgressionDirection::LeftToRight,
        }
    }

    #[test]
    fn spine_marks_page_spreads_and_centers_double_pages() {
        let mut book = sample_book();
        book.fixed_layout = true;
        book.chapters = vec![
            test_page("page-0001", 600, 837),
            test_page("page-0002", 600, 837),
            test_page("page-0003", 600, 837),
            test_page("page-0004", 1200, 837),
            test_page("page-0005", 600, 837),
        ];
        let opf = build_content_opf(&book);
        assert!(opf.contains("<meta property=\"rendition:spread\">auto</meta>"));
        assert!(opf.contains("<itemref idref=\"page-0001\" properties=\"page-spread-right\"/>"));
        assert!(opf.contains("<itemref idref=\"page-0002\" properties=\"page-spread-left\"/>"));
        assert!(opf.contains("<itemref idref=\"page-0003\" properties=\"page-spread-right\"/>"));
        assert!(opf.contains(
            "<itemref idref=\"page-0004\" properties=\"rendition:page-spread-center\"/>"
        ));
        assert!(opf.contains("<itemref idref=\"page-0005\" properties=\"page-spread-left\"/>"));
    }

    #[test]
    fn centered_spread_after_left_page_restarts_with_left() {
        let mut book = sample_book();
        book.fixed_layout = true;
        book.chapters = vec![
            test_page("page-0001", 600, 837),
            test_page("page-0002", 600, 837),
            test_page("page-0003", 1200, 837),
            test_page("page-0004", 600, 837),
        ];
        let opf = build_content_opf(&book);
        assert!(opf.contains("<itemref idref=\"page-0001\" properties=\"page-spread-right\"/>"));
        assert!(opf.contains("<itemref idref=\"page-0002\" properties=\"page-spread-left\"/>"));
        assert!(opf.contains(
            "<itemref idref=\"page-0003\" properties=\"rendition:page-spread-center\"/>"
        ));
        assert!(opf.contains("<itemref idref=\"page-0004\" properties=\"page-spread-left\"/>"));
    }

    #[test]
    fn right_to_left_book_starts_on_left_and_restarts_right_after_centered_spread() {
        let mut book = sample_book();
        book.fixed_layout = true;
        book.page_progression_direction = PageProgressionDirection::RightToLeft;
        book.chapters = vec![
            test_page("page-0001", 600, 837),
            test_page("page-0002", 600, 837),
            test_page("page-0003", 600, 837),
            test_page("page-0004", 1200, 837),
            test_page("page-0005", 600, 837),
        ];
        let opf = build_content_opf(&book);
        assert!(opf.contains("<itemref idref=\"page-0001\" properties=\"page-spread-left\"/>"));
        assert!(opf.contains("<itemref idref=\"page-0002\" properties=\"page-spread-right\"/>"));
        assert!(opf.contains("<itemref idref=\"page-0003\" properties=\"page-spread-left\"/>"));
        assert!(opf.contains(
            "<itemref idref=\"page-0004\" properties=\"rendition:page-spread-center\"/>"
        ));
        assert!(opf.contains("<itemref idref=\"page-0005\" properties=\"page-spread-right\"/>"));
    }

    fn test_page(id: &str, width: u32, height: u32) -> RenderedChapter {
        RenderedChapter {
            id: id.to_string(),
            title: id.to_string(),
            file_name: format!("{id}.xhtml"),
            markdown: String::new(),
            xhtml: format!(
                "<html><head><meta name=\"viewport\" content=\"width={width}, height={height}\" /></head></html>"
            ),
        }
    }

    #[test]
    fn content_opf_includes_dcterms_modified() {
        let opf = build_content_opf(&sample_book());
        assert!(
            opf.contains("<meta property=\"dcterms:modified\">"),
            "OPF must declare a dcterms:modified property for EPUB 3 validity"
        );
        // Whole-second xsd:dateTime in UTC (ends with `Z`), e.g. 2024-01-02T03:04:05Z.
        assert!(opf.contains("T") && opf.contains("Z</meta>"));
    }

    #[test]
    fn validation_failure_preserves_destination_and_removes_temporary_epub() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let destination = directory.path().join("book.epub");
        let original_bytes = b"existing destination bytes";
        fs::write(&destination, original_bytes).expect("existing destination should be written");
        let entries_before = directory_entries(directory.path());

        let result: Result<()> = package_and_publish(
            &sample_book(),
            &destination,
            |staged_path| {
                assert_eq!(staged_path.parent(), Some(directory.path()));
                assert_eq!(
                    staged_path.extension().and_then(|value| value.to_str()),
                    Some("epub")
                );
                ZipArchive::new(File::open(staged_path).expect("staged EPUB should be readable"))
                    .expect("staged EPUB should be a readable zip archive");
                Err(BaegunError::validation("forced validation failure"))
            },
            || Ok(()),
        );

        let error = result.expect_err("validation failure should prevent publication");
        assert_eq!(error.kind, ErrorKind::Validation);
        assert_eq!(
            fs::read(&destination).expect("existing destination should remain readable"),
            original_bytes
        );
        assert_eq!(directory_entries(directory.path()), entries_before);
    }

    #[test]
    fn source_moved_to_destination_during_validation_blocks_publication() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let source = directory.path().join("source.pdf");
        let destination = directory.path().join("book.epub");
        let source_bytes = b"source bytes must survive";
        fs::write(&source, source_bytes).expect("source fixture should be written");
        let (_source_file, source_identity) =
            open_source_distinct_from_destination(&source, &destination)
                .expect("source and missing destination should be distinct");

        let result: Result<()> = package_and_publish(
            &sample_book(),
            &destination,
            |staged_path| {
                ZipArchive::new(File::open(staged_path).expect("staged EPUB should be readable"))
                    .expect("staged EPUB should be a readable zip archive");
                fs::rename(&source, &destination)
                    .expect("source should move to destination during validation");
                Ok(())
            },
            || ensure_destination_is_distinct(&source_identity, &source, &destination),
        );

        let error = result.expect_err("source identity at destination should block publication");
        assert_eq!(error.kind, ErrorKind::BadArgs);
        assert!(error.message.contains("same filesystem file"));
        assert!(!source.exists());
        assert_eq!(
            fs::read(&destination).expect("moved source should remain at destination"),
            source_bytes
        );
        assert_eq!(
            directory_entries(directory.path()),
            vec![destination
                .file_name()
                .expect("destination should have a file name")
                .to_os_string()]
        );
    }

    fn directory_entries(path: &Path) -> Vec<OsString> {
        let mut entries = fs::read_dir(path)
            .expect("directory should be readable")
            .map(|entry| {
                entry
                    .expect("directory entry should be readable")
                    .file_name()
            })
            .collect::<Vec<_>>();
        entries.sort();
        entries
    }
}
