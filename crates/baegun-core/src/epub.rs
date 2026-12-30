use crate::errors::{BaegunError, Result};
use crate::models::RenderedBook;
use crate::output::AtomicOutput;
use regex::Regex;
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

struct PageEntry {
    href: String,
    label: String,
}

struct NavHeading {
    level: u8,
    id: String,
    text: String,
}

fn xml_unescape(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(position) = rest.find('&') {
        output.push_str(&rest[..position]);
        let after = &rest[position + 1..];
        if let Some(end) = after.find(';') {
            let entity = &after[..end];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                output.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        output.push('&');
        rest = after;
    }
    output.push_str(rest);
    output
}

fn extract_attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(xml_unescape(&rest[..end]))
}

fn collect_page_entries(book: &RenderedBook) -> Vec<PageEntry> {
    let mut entries = Vec::new();
    for chapter in &book.chapters {
        let mut content = chapter.xhtml.as_str();
        while let Some(position) = content.find("<span") {
            let after = &content[position + 5..];
            let Some(end) = after.find('>') else {
                break;
            };
            let tag = &after[..end];
            if tag.contains("epub:type=\"pagebreak\"") {
                if let Some(id) = extract_attribute(tag, "id") {
                    let label = extract_attribute(tag, "aria-label")
                        .or_else(|| extract_attribute(tag, "title"))
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| id.trim_start_matches("page-").to_owned());
                    entries.push(PageEntry {
                        href: format!("text/{}#{}", chapter.file_name, id),
                        label,
                    });
                }
            }
            content = &after[end + 1..];
        }
    }
    entries
}

fn chapter_headings(chapter: &crate::models::RenderedChapter) -> Vec<NavHeading> {
    let Ok(heading_re) = Regex::new(r#"(?s)<h([1-6])[^>]*\bid="([^"]+)"[^>]*>(.*?)</h[1-6]>"#)
    else {
        return Vec::new();
    };
    let Ok(tag_re) = Regex::new(r"<[^>]+>") else {
        return Vec::new();
    };
    let mut headings = Vec::new();
    for captures in heading_re.captures_iter(&chapter.xhtml) {
        let level = captures
            .get(1)
            .and_then(|value| value.as_str().parse::<u8>().ok())
            .unwrap_or(2);
        if level <= 1 {
            continue;
        }
        let id = captures
            .get(2)
            .map(|value| xml_unescape(value.as_str()))
            .unwrap_or_default();
        let raw_text = captures.get(3).map(|value| value.as_str()).unwrap_or("");
        let plain = xml_unescape(&tag_re.replace_all(raw_text, ""));
        let text = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        if !id.trim().is_empty() && !text.is_empty() {
            headings.push(NavHeading {
                level,
                id: id.trim().to_owned(),
                text,
            });
        }
    }
    headings
}

fn render_nested_toc(
    headings: &[NavHeading],
    index: &mut usize,
    parent_level: u8,
    file_name: &str,
    output: &mut String,
) {
    output.push_str("<ol>\n");
    while *index < headings.len() {
        let heading = &headings[*index];
        if heading.level <= parent_level {
            break;
        }
        *index += 1;
        output.push_str(&format!(
            "<li><a href=\"text/{}#{}\">{}</a>",
            xml_escape(file_name),
            xml_escape(&heading.id),
            xml_escape(&heading.text)
        ));
        if *index < headings.len() && headings[*index].level > heading.level {
            render_nested_toc(headings, index, heading.level, file_name, output);
        }
        output.push_str("</li>\n");
    }
    output.push_str("</ol>\n");
}

fn build_nav_xhtml(book: &RenderedBook) -> String {
    let mut items = String::new();
    for chapter in &book.chapters {
        items.push_str(&format!(
            "      <li><a href=\"text/{}\">{}</a>",
            xml_escape(&chapter.file_name),
            xml_escape(&chapter.title)
        ));
        let headings = chapter_headings(chapter);
        if !headings.is_empty() {
            let mut index = 0_usize;
            let mut nested = String::new();
            render_nested_toc(&headings, &mut index, 1, &chapter.file_name, &mut nested);
            items.push('\n');
            items.push_str(&nested);
        }
        items.push_str("</li>\n");
    }

    let page_entries = collect_page_entries(book);
    let page_list = if book.fixed_layout {
        format!(
            "    <nav epub:type=\"page-list\" id=\"page-list\">\n      <h2>Pages</h2>\n      <ol>\n{}      </ol>\n    </nav>\n",
            items
        )
    } else if !page_entries.is_empty() {
        let mut page_items = String::new();
        for entry in &page_entries {
            page_items.push_str(&format!(
                "        <li><a href=\"{}\">{}</a></li>\n",
                xml_escape(&entry.href),
                xml_escape(&entry.label)
            ));
        }
        format!(
            "    <nav epub:type=\"page-list\" id=\"page-list\">\n      <h2>Pages</h2>\n      <ol>\n{}      </ol>\n    </nav>\n",
            page_items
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

fn build_accessibility_meta(
    book: &RenderedBook,
    has_page_list: bool,
    has_headings: bool,
    has_images: bool,
) -> String {
    let mut meta = String::new();
    if book.fixed_layout {
        meta.push_str("    <meta property=\"schema:accessMode\">visual</meta>\n");
        meta.push_str("    <meta property=\"schema:accessModeSufficient\">visual</meta>\n");
    } else {
        meta.push_str("    <meta property=\"schema:accessMode\">textual</meta>\n");
        if has_images {
            meta.push_str("    <meta property=\"schema:accessMode\">visual</meta>\n");
        } else {
            meta.push_str("    <meta property=\"schema:accessModeSufficient\">textual</meta>\n");
        }
    }
    meta.push_str("    <meta property=\"schema:accessibilityFeature\">tableOfContents</meta>\n");
    meta.push_str("    <meta property=\"schema:accessibilityFeature\">readingOrder</meta>\n");
    if !book.fixed_layout && has_headings {
        meta.push_str(
            "    <meta property=\"schema:accessibilityFeature\">structuralNavigation</meta>\n",
        );
    }
    if has_page_list {
        meta.push_str("    <meta property=\"schema:accessibilityFeature\">pageNavigation</meta>\n");
    }
    if !book.fixed_layout && has_page_list {
        meta.push_str(
            "    <meta property=\"schema:accessibilityFeature\">pageBreakMarkers</meta>\n",
        );
        let source = page_break_source(book);
        meta.push_str(&format!(
            "    <meta property=\"pageBreakSource\">{}</meta>\n",
            xml_escape(&source)
        ));
    }
    meta.push_str("    <meta property=\"schema:accessibilityHazard\">none</meta>\n");
    meta
}

fn page_break_source(book: &RenderedBook) -> String {
    let title = book.title.trim();
    let publisher = book
        .publisher
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match (title.is_empty(), publisher) {
        (false, Some(publisher)) => format!("{title}, {publisher}"),
        (false, None) => title.to_owned(),
        (true, Some(publisher)) => publisher.to_owned(),
        (true, None) => "PDF".to_owned(),
    }
}

fn build_cover_xhtml(book: &RenderedBook, cover_image: &str) -> String {
    let escaped_title = xml_escape(&book.title);
    let escaped_lang = xml_escape(&book.language);
    let escaped_src = xml_escape(&format!("../images/{cover_image}"));

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{escaped_lang}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>{escaped_title}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"cover-page\">\n    <section class=\"cover-frame\">\n      <img src=\"{escaped_src}\" alt=\"{escaped_title}\" />\n    </section>\n  </body>\n</html>\n"
    )
}

fn build_content_opf(book: &RenderedBook) -> String {
    let mut manifest = String::from(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n    <item id=\"css\" href=\"styles/book.css\" media-type=\"text/css\"/>\n",
    );
    let mut spine = String::new();

    if book.cover_image.is_some() && !book.fixed_layout {
        manifest.push_str(
            "    <item id=\"cover\" href=\"text/cover.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
        );
        spine.push_str("    <itemref idref=\"cover\"/>\n");
    }

    for chapter in &book.chapters {
        manifest.push_str(&format!(
            "    <item id=\"{}\" href=\"text/{}\" media-type=\"application/xhtml+xml\"/>\n",
            chapter.id, chapter.file_name
        ));
        spine.push_str(&format!("    <itemref idref=\"{}\"/>\n", chapter.id));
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
            "    <meta property=\"rendition:layout\">pre-paginated</meta>\n    <meta property=\"rendition:orientation\">auto</meta>\n    <meta property=\"rendition:spread\">none</meta>\n",
        )
    } else {
        String::new()
    };
    let page_entries = collect_page_entries(book);
    let has_page_list = book.fixed_layout || !page_entries.is_empty();
    let has_headings = book
        .chapters
        .iter()
        .any(|chapter| !chapter_headings(chapter).is_empty() || chapter.xhtml.contains("<h1"));
    let accessibility_meta =
        build_accessibility_meta(book, has_page_list, has_headings, !book.images.is_empty());

    let mut prefix_tokens = vec!["schema: http://schema.org/"];
    if book.fixed_layout {
        prefix_tokens.push("rendition: http://www.idpf.org/vocab/rendition/#");
    }
    let package_prefix = format!(" prefix=\"{}\"", prefix_tokens.join(" "));
    let spine_direction = if book.fixed_layout {
        format!(
            " page-progression-direction=\"{}\"",
            book.page_progression_direction.as_str()
        )
    } else {
        String::new()
    };

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"bookid\" version=\"3.0\"{}>\n  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n    <dc:identifier id=\"bookid\">urn:sha256:{}</dc:identifier>\n    <dc:title>{}</dc:title>\n{}    <dc:language>{}</dc:language>\n{}{}{}{}{}{}  </metadata>\n  <manifest>\n{}  </manifest>\n  <spine{}>\n{}  </spine>\n</package>\n",
        package_prefix,
        xml_escape(&book.source_hash),
        xml_escape(&book.title),
        author_meta,
        xml_escape(&book.language),
        publisher_meta,
        description_meta,
        subject_meta,
        accessibility_meta,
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
    use super::{build_content_opf, build_nav_xhtml, package_and_publish};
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
    fn navigation_nests_headings_and_lists_original_pages() {
        let mut book = sample_book();
        book.chapters[0].xhtml = concat!(
            "<html><body>",
            "<h1 id=\"one\">One</h1>",
            "<h2 id=\"part-a\">Part A</h2>",
            "<p>Text</p>",
            "<h3 id=\"detail\">Detail</h3>",
            "<h2 id=\"part-b\">Part B</h2>",
            "<span epub:type=\"pagebreak\" role=\"doc-pagebreak\" id=\"page-002\" aria-label=\"iv\"></span>",
            "</body></html>"
        )
        .to_string();
        let nav = build_nav_xhtml(&book);
        assert!(nav.contains("href=\"text/chapter-001-one.xhtml#part-a\""));
        assert!(nav.contains("<ol>\n<li><a href=\"text/chapter-001-one.xhtml#part-a\">Part A</a>"));
        assert!(nav.contains("href=\"text/chapter-001-one.xhtml#detail\""));
        assert!(nav.contains("href=\"text/chapter-001-one.xhtml#part-b\""));
        assert!(nav.contains("epub:type=\"page-list\""));
        assert!(nav.contains("href=\"text/chapter-001-one.xhtml#page-002\">iv</a>"));
    }

    #[test]
    fn accessibility_metadata_is_truthful_for_text_and_fixed_layout() {
        let text_opf = build_content_opf(&sample_book());
        assert!(text_opf.contains("prefix=\"schema: http://schema.org/\""));
        assert!(text_opf.contains("<meta property=\"schema:accessMode\">textual</meta>"));
        assert!(text_opf.contains("<meta property=\"schema:accessModeSufficient\">textual</meta>"));
        assert!(text_opf
            .contains("<meta property=\"schema:accessibilityFeature\">tableOfContents</meta>"));
        assert!(
            text_opf.contains("<meta property=\"schema:accessibilityFeature\">readingOrder</meta>")
        );
        assert!(text_opf.contains("<meta property=\"schema:accessibilityHazard\">none</meta>"));
        assert!(!text_opf.contains("pageNavigation"));
        assert!(!text_opf.contains("pageBreakMarkers"));
        assert!(!text_opf.contains("printPageNumbers"));
        assert!(!text_opf.contains("pageBreakSource"));

        let mut fixed = sample_book();
        fixed.fixed_layout = true;
        let fixed_opf = build_content_opf(&fixed);
        assert!(fixed_opf.contains("prefix=\"schema: http://schema.org/ rendition: http://www.idpf.org/vocab/rendition/#\""));
        assert!(fixed_opf.contains("<meta property=\"schema:accessMode\">visual</meta>"));
        assert!(!fixed_opf.contains("<meta property=\"schema:accessMode\">textual</meta>"));
        assert!(fixed_opf
            .contains("<meta property=\"schema:accessibilityFeature\">pageNavigation</meta>"));
        assert!(!fixed_opf.contains("pageBreakMarkers"));
        assert!(!fixed_opf.contains("printPageNumbers"));
        assert!(!fixed_opf.contains("pageBreakSource"));
    }

    #[test]
    fn page_break_metadata_names_source_and_markers() {
        let mut book = sample_book();
        book.title = "Ledger".to_string();
        book.publisher = Some("ACME Press".to_string());
        book.chapters[0].xhtml = concat!(
            "<html><body><p>",
            "<span epub:type=\"pagebreak\" role=\"doc-pagebreak\" id=\"page-002\" aria-label=\"IV\"></span>",
            "Text</p></body></html>"
        )
        .to_string();
        let opf = build_content_opf(&book);
        assert!(
            opf.contains("<meta property=\"schema:accessibilityFeature\">pageBreakMarkers</meta>")
        );
        assert!(!opf.contains("printPageNumbers"));
        assert!(opf.contains("<meta property=\"pageBreakSource\">Ledger, ACME Press</meta>"));
        let nav = build_nav_xhtml(&book);
        assert!(nav.contains("href=\"text/chapter-001-one.xhtml#page-002\">IV</a>"));

        let mut without_publisher = book.clone();
        without_publisher.publisher = None;
        let opf_without_publisher = build_content_opf(&without_publisher);
        assert!(opf_without_publisher.contains("<meta property=\"pageBreakSource\">Ledger</meta>"));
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
