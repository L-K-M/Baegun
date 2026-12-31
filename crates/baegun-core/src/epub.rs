use crate::errors::{BaegunError, Result};
use crate::models::{ImageBytes, PageProgressionDirection, RenderedBook};
use crate::output::AtomicOutput;
use regex::Regex;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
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

    if let Some(cover_image) = book.cover_image.as_ref().filter(|_| needs_cover_page(book)) {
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
        match &image.bytes {
            ImageBytes::Memory(bytes) => {
                zip.write_all(bytes).map_err(io_error(&zip_path))?;
            }
            ImageBytes::Spooled {
                file,
                offset,
                length,
            } => {
                let mut reader = File::open(file.path()).map_err(io_error(&zip_path))?;
                reader
                    .seek(SeekFrom::Start(*offset))
                    .map_err(io_error(&zip_path))?;
                let mut limited = reader.take(*length);
                std::io::copy(&mut limited, &mut zip).map_err(io_error(&zip_path))?;
                if limited.limit() != 0 {
                    return Err(BaegunError::epub(format!(
                        "Failed writing '{zip_path}': spooled image ended early."
                    )));
                }
            }
        }
    }

    zip.finish().map_err(|error| {
        BaegunError::epub(format!("Failed finalizing EPUB zip stream: {error}"))
    })?;

    Ok(())
}

/// A dedicated cover page is only needed when the cover image is not already
/// shown in the reading order. Otherwise the reader would see the same picture
/// twice at the start of the book; the manifest still marks it as the cover.
fn needs_cover_page(book: &RenderedBook) -> bool {
    if book.fixed_layout {
        return false;
    }
    let Some(cover_image) = book.cover_image.as_deref() else {
        return false;
    };
    let reference = format!("../images/{cover_image}");
    !book
        .chapters
        .iter()
        .any(|chapter| chapter.xhtml.contains(&reference))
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

fn render_chapter_toc_item(chapter: &crate::models::RenderedChapter, indent: &str) -> String {
    let mut item = format!(
        "{indent}<li><a href=\"text/{}\">{}</a>",
        xml_escape(&chapter.file_name),
        xml_escape(&chapter.title)
    );
    let headings = chapter_headings(chapter);
    if !headings.is_empty() {
        let mut index = 0_usize;
        let mut nested = String::new();
        render_nested_toc(&headings, &mut index, 1, &chapter.file_name, &mut nested);
        item.push('\n');
        item.push_str(&nested);
    }
    item.push_str("</li>\n");
    item
}

fn build_nav_xhtml(book: &RenderedBook) -> String {
    let mut fixed_page_items = String::new();
    if book.fixed_layout {
        for chapter in &book.chapters {
            fixed_page_items.push_str(&format!(
                "      <li><a href=\"text/{}\">{}</a></li>\n",
                xml_escape(&chapter.file_name),
                xml_escape(&chapter.title)
            ));
        }
    }
    let toc_items = build_toc_items(book);

    let page_entries = collect_page_entries(book);
    let page_list = if book.fixed_layout {
        format!(
            "    <nav epub:type=\"page-list\" id=\"page-list\">\n      <h2>Pages</h2>\n      <ol>\n{}      </ol>\n    </nav>\n",
            fixed_page_items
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

    let direction = if book.page_progression_direction == PageProgressionDirection::RightToLeft {
        " dir=\"rtl\""
    } else {
        ""
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{}\" lang=\"{}\"{}>\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>Contents</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\" />\n  </head>\n  <body>\n    <nav epub:type=\"toc\" id=\"toc\">\n      <h1>Contents</h1>\n      <ol>\n{}      </ol>\n    </nav>\n{}  </body>\n</html>\n",
        xml_escape(&book.language),
        xml_escape(&book.language),
        direction,
        toc_items,
        page_list,
    )
}

fn build_toc_items(book: &RenderedBook) -> String {
    let mut items = String::new();
    let mut index = 0;
    while index < book.chapters.len() {
        let group = book
            .extras
            .page_groups
            .get(index)
            .map(String::as_str)
            .unwrap_or("");
        if group.is_empty() {
            items.push_str(&render_chapter_toc_item(&book.chapters[index], "      "));
            index += 1;
            continue;
        }

        let start = index;
        let mut end = index + 1;
        while end < book.chapters.len()
            && book
                .extras
                .page_groups
                .get(end)
                .map(String::as_str)
                .unwrap_or("")
                == group
        {
            end += 1;
        }
        let first = &book.chapters[start];
        items.push_str(&format!(
            "      <li><a href=\"text/{}\">{}</a>\n        <ol>\n",
            xml_escape(&first.file_name),
            xml_escape(group)
        ));
        for chapter in &book.chapters[start..end] {
            items.push_str(&format!(
                "          <li><a href=\"text/{}\">{}</a></li>\n",
                xml_escape(&chapter.file_name),
                xml_escape(&chapter.title)
            ));
        }
        items.push_str("        </ol>\n      </li>\n");
        index = end;
    }
    items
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
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{escaped_lang}\" lang=\"{escaped_lang}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>{escaped_title}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"cover-page\">\n    <section class=\"cover-frame\">\n      <img src=\"{escaped_src}\" alt=\"{escaped_title}\" />\n    </section>\n  </body>\n</html>\n"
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

    if needs_cover_page(book) {
        manifest.push_str(
            "    <item id=\"cover\" href=\"text/cover.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
        );
        spine.push_str("    <itemref idref=\"cover\"/>\n");
    }

    for (index, chapter) in book.chapters.iter().enumerate() {
        let properties = if chapter.xhtml.contains("<math") {
            " properties=\"mathml\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "    <item id=\"{}\" href=\"text/{}\" media-type=\"application/xhtml+xml\"{properties}/>\n",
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

    let title_meta = build_title_metadata(&book.title);
    let author_meta = build_author_metadata(book.author.as_deref());
    let isbn_meta = book
        .isbn
        .as_deref()
        .and_then(crate::metadata::normalize_isbn)
        .map(|isbn| {
            format!(
                "    <dc:identifier id=\"isbn\">urn:isbn:{}</dc:identifier>\n",
                xml_escape(&isbn)
            )
        })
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
    let series_meta = book
        .extras
        .series
        .as_ref()
        .map(|series| {
            let mut text = format!(
                "    <meta property=\"belongs-to-collection\" id=\"series\">{}</meta>\n    <meta refines=\"#series\" property=\"collection-type\">series</meta>\n",
                xml_escape(&series.name)
            );
            if let Some(position) = series.position.as_ref() {
                text.push_str(&format!(
                    "    <meta refines=\"#series\" property=\"group-position\">{}</meta>\n",
                    xml_escape(position)
                ));
            }
            if let Some(volume) = series.volume.as_ref() {
                text.push_str(&format!(
                    "    <meta property=\"schema:volumeNumber\">{}</meta>\n",
                    xml_escape(volume)
                ));
            }
            text
        })
        .unwrap_or_default();
    let contributors_meta = book
        .extras
        .contributors
        .iter()
        .enumerate()
        .map(|(index, contributor)| {
            let id = format!("contributor-{}", index + 1);
            format!(
                "    <dc:contributor id=\"{id}\">{}</dc:contributor>\n    <meta refines=\"#{id}\" property=\"role\" scheme=\"marc:relators\">{}</meta>\n",
                xml_escape(&contributor.name),
                xml_escape(contributor.role)
            )
        })
        .collect::<String>();
    let identifiers_meta = book
        .extras
        .identifiers
        .iter()
        .map(|identifier| {
            format!(
                "    <dc:identifier>{}</dc:identifier>\n",
                xml_escape(identifier)
            )
        })
        .collect::<String>();
    let source_meta = book
        .extras
        .source_url
        .as_ref()
        .map(|source_url| {
            format!(
                "    <dc:source>{}</dc:source>\n",
                xml_escape(source_url)
            )
        })
        .unwrap_or_default();
    let date_meta = match book.extras.date.as_ref() {
        Some(date) => format!("    <dc:date>{}</dc:date>\n", xml_escape(date)),
        None => build_date_metadata(book.year.as_deref()),
    };
    let extras_meta = format!("{series_meta}{contributors_meta}{identifiers_meta}{source_meta}");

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
    let spine_direction = if book.fixed_layout
        || book.page_progression_direction == PageProgressionDirection::RightToLeft
    {
        format!(
            " page-progression-direction=\"{}\"",
            book.page_progression_direction.as_str()
        )
    } else {
        String::new()
    };

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"bookid\" version=\"3.0\"{}>\n  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n    <dc:identifier id=\"bookid\">urn:sha256:{}</dc:identifier>\n{}{}    <dc:language>{}</dc:language>\n{}{}{}{}{}{}{}    {}{}  </metadata>\n  <manifest>\n{}  </manifest>\n  <spine{}>\n{}  </spine>\n</package>\n",
        package_prefix,
        xml_escape(&book.source_hash),
        title_meta,
        isbn_meta,
        xml_escape(&book.language),
        author_meta,
        publisher_meta,
        description_meta,
        subject_meta,
        date_meta,
        accessibility_meta,
        modified_meta,
        rendition_meta,
        extras_meta,
        manifest,
        spine_direction,
        spine,
    )
}

fn build_title_metadata(title: &str) -> String {
    let (main, subtitle) = split_title(title);
    let mut metadata = format!(
        "    <dc:title id=\"title\">{}</dc:title>\n    <meta refines=\"#title\" property=\"title-type\">main</meta>\n",
        xml_escape(main)
    );
    if let Some(subtitle) = subtitle {
        metadata.push_str(&format!(
            "    <dc:title id=\"subtitle\">{}</dc:title>\n    <meta refines=\"#subtitle\" property=\"title-type\">subtitle</meta>\n",
            xml_escape(subtitle)
        ));
    }
    metadata
}

fn build_author_metadata(author: Option<&str>) -> String {
    let authors = split_authors(author);
    let multiple = authors.len() > 1;
    let mut metadata = String::new();
    for (index, name) in authors.iter().enumerate() {
        let id = if multiple {
            format!("creator-{}", index + 1)
        } else {
            String::from("creator")
        };
        metadata.push_str(&format!(
            "    <dc:creator id=\"{}\">{}</dc:creator>\n",
            id,
            xml_escape(name)
        ));
        if let Some(sort_name) = author_sort_name(name) {
            metadata.push_str(&format!(
                "    <meta refines=\"#{id}\" property=\"file-as\">{}</meta>\n",
                xml_escape(&sort_name)
            ));
        }
    }
    metadata
}

fn build_date_metadata(year: Option<&str>) -> String {
    let Some(year) = year.map(str::trim).filter(|value| {
        value.len() == 4 && value.chars().all(|character| character.is_ascii_digit())
    }) else {
        return String::new();
    };
    format!("    <dc:date>{}</dc:date>\n", xml_escape(year))
}

fn split_title(title: &str) -> (&str, Option<&str>) {
    let trimmed = title.trim();
    if let Some((main, subtitle)) = trimmed.split_once(": ") {
        let main = main.trim();
        let subtitle = subtitle.trim();
        if !main.is_empty() && !subtitle.is_empty() {
            return (main, Some(subtitle));
        }
    }
    (trimmed, None)
}

fn split_authors(author: Option<&str>) -> Vec<String> {
    let Some(author) = author.map(str::trim).filter(|value| !value.is_empty()) else {
        return Vec::new();
    };

    let semicolon_parts = author
        .split(';')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    if semicolon_parts.len() > 1 {
        return semicolon_parts.into_iter().map(str::to_owned).collect();
    }

    let comma_parts = author
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    if comma_parts.len() > 1
        && comma_parts
            .iter()
            .all(|part| part.split_whitespace().count() >= 2)
    {
        return comma_parts.into_iter().map(str::to_owned).collect();
    }

    vec![author.to_owned()]
}

fn author_sort_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains(',') {
        return None;
    }

    let mut parts = trimmed.split_whitespace().collect::<Vec<_>>();
    if parts.len() < 2 {
        return None;
    }

    let last = parts.pop()?;
    let mut sort_name = last.to_owned();
    while let Some(previous) = parts.last() {
        if matches!(
            previous.to_lowercase().as_str(),
            "van" | "von" | "de" | "del" | "da" | "di" | "la" | "le" | "der" | "den" | "du"
        ) {
            sort_name = format!("{previous} {sort_name}");
            parts.pop();
        } else {
            break;
        }
    }

    if parts.is_empty() {
        return None;
    }
    Some(format!("{sort_name}, {}", parts.join(" ")))
}

fn current_utc_timestamp() -> String {
    // EPUB 3 expects an xsd:dateTime in UTC with whole seconds, e.g. 2024-01-02T03:04:05Z.
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn book_css() -> &'static str {
    r#"body {
  line-height: 1.5;
  margin: 0;
  padding: 1.25em 1.4em;
  text-align: start;
  hyphens: auto;
  -webkit-hyphens: auto;
  hyphenate-limit-chars: 5 3 3;
  overflow-wrap: break-word;
}

:lang(ja), :lang(zh), :lang(ko), :lang(ar), :lang(he), :lang(fa), :lang(ur) {
  hyphens: none;
  -webkit-hyphens: none;
}

:lang(ja), :lang(zh) {
  line-break: strict;
}

h1, h2, h3, h4, h5, h6 {
  line-height: 1.2;
  margin: 1.3em 0 0.55em;
  font-weight: bold;
  break-after: avoid;
  page-break-after: avoid;
}

h1 { font-size: 1.7em; }
h2 { font-size: 1.4em; }
h3 { font-size: 1.2em; }
h4, h5, h6 { font-size: 1em; }

body.chapter > h1:first-child,
body.chapter > h2:first-child {
  margin-top: 0;
}

p {
  margin: 0 0 0.75em;
  orphans: 2;
  widows: 2;
}

ul, ol {
  margin: 0.6em 0 0.8em;
  padding-inline-start: 1.5em;
}

li {
  margin: 0.2em 0;
}

li > ul, li > ol {
  margin: 0.2em 0;
}

a {
  color: inherit;
  text-decoration: underline;
  overflow-wrap: anywhere;
}

img {
  max-width: 100%;
  height: auto;
  break-inside: avoid;
  page-break-inside: avoid;
}

figure {
  margin: 1em 0;
  break-inside: avoid;
}

figcaption {
  font-size: 0.9em;
  margin-top: 0.35em;
  text-align: center;
}

hr {
  border: 0;
  border-top: 1px solid;
  width: 30%;
  margin: 1.5em auto;
  opacity: 0.55;
}

blockquote,
aside.callout {
  margin: 1em 0;
  padding: 0.6em 0.85em;
  border: 0;
  border-inline-start: 0.2em solid;
  background-color: rgba(128, 128, 128, 0.12);
}

pre {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  margin: 1em 0;
  padding: 0.6em 0.75em;
  background-color: rgba(128, 128, 128, 0.12);
  font-size: 0.9em;
  hyphens: none;
}

code, kbd, samp {
  font-family: monospace;
  font-size: 0.95em;
  hyphens: none;
}

pre code {
  font-size: 1em;
}

table {
  border-collapse: collapse;
  width: 100%;
  max-width: 100%;
  margin: 1em 0;
  font-size: 0.85em;
}

thead {
  display: table-header-group;
}

tr {
  break-inside: avoid;
  page-break-inside: avoid;
}

th, td {
  border: 1px solid;
  padding: 0.2em 0.25em;
  vertical-align: top;
  overflow-wrap: break-word;
  hyphens: auto;
  -webkit-hyphens: auto;
}

@media (max-width: 480px) {
  table { font-size: 0.68em; }
  th, td { padding: 0.1em 0.12em; }
}

body.cover-page {
  margin: 0;
  padding: 0;
  text-align: center;
}

.cover-frame {
  margin: 0;
  padding: 0;
  text-align: center;
}

.cover-frame img {
  display: block;
  margin: 0 auto;
  max-width: 100%;
  max-height: 90vh;
  width: auto;
  height: auto;
  object-fit: contain;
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


aside.callout {
  border-inline-start: 3px solid;
  padding: 0.6em 0.8em;
  margin: 0.9em 0;
}

figure.figure,
figure.table {
  margin: 1em 0;
}

figure img {
  display: block;
  margin: 0 auto;
}

figcaption {
  font-size: 0.9em;
  font-style: italic;
  margin-top: 0.4em;
}
"#
}

fn xml_escape(input: &str) -> String {
    crate::sanitize::escape_xml_attribute(input)
}

fn zip_error(path: &str) -> impl Fn(zip::result::ZipError) -> BaegunError + '_ {
    move |error| BaegunError::epub(format!("Failed writing zip entry '{path}': {error}"))
}

fn io_error(path: &str) -> impl Fn(std::io::Error) -> BaegunError + '_ {
    move |error| BaegunError::epub(format!("Failed writing '{path}': {error}"))
}

#[cfg(test)]
mod tests {
    use super::{book_css, build_content_opf, build_nav_xhtml, package_and_publish};
    use crate::errors::{BaegunError, ErrorKind, Result};
    use crate::models::{
        ImageAsset, ImageBytes, PageProgressionDirection, RenderedBook, RenderedChapter,
    };
    use crate::output::{ensure_destination_is_distinct, open_source_distinct_from_destination};
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::io::{Read, Seek, Write};
    use std::path::Path;
    use std::sync::Arc;
    use zip::ZipArchive;

    fn sample_book() -> RenderedBook {
        RenderedBook {
            title: "Example".to_string(),
            author: None,
            language: "en".to_string(),
            publisher: None,
            description: None,
            subjects: Vec::new(),
            year: None,
            isbn: None,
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
            warnings: Vec::new(),
            extras: Default::default(),
        }
    }

    #[test]
    fn content_opf_emits_creators_subtitle_date_and_isbn() {
        let mut book = sample_book();
        book.title = "Quiet Lanes: Measuring Traffic".to_string();
        book.author = Some("M. Oduya, L. Petrescu".to_string());
        book.year = Some("2012".to_string());
        book.isbn = Some("9780306406157".to_string());

        let opf = build_content_opf(&book);
        assert!(opf.contains("<dc:title id=\"title\">Quiet Lanes</dc:title>"));
        assert!(opf.contains("<dc:title id=\"subtitle\">Measuring Traffic</dc:title>"));
        assert!(opf.contains("<dc:creator id=\"creator-1\">M. Oduya</dc:creator>"));
        assert!(opf.contains("<meta refines=\"#creator-1\" property=\"file-as\">Oduya, M.</meta>"));
        assert!(opf.contains("<dc:creator id=\"creator-2\">L. Petrescu</dc:creator>"));
        assert!(
            opf.contains("<meta refines=\"#creator-2\" property=\"file-as\">Petrescu, L.</meta>")
        );
        assert!(opf.contains("<dc:date>2012</dc:date>"));
        assert!(opf.contains("<dc:identifier id=\"isbn\">urn:isbn:9780306406157</dc:identifier>"));
    }

    #[test]
    fn content_opf_keeps_inverted_author_whole() {
        let mut book = sample_book();
        book.author = Some("Carroll, Lewis".to_string());
        let opf = build_content_opf(&book);
        assert!(opf.contains("<dc:creator id=\"creator\">Carroll, Lewis</dc:creator>"));
        assert!(!opf.contains("creator-2"));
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
    fn content_opf_declares_mathml_property_for_chapter_with_math() {
        let mut book = sample_book();
        book.chapters[0].xhtml =
            "<p><math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi>x</mi></math></p>"
                .to_string();
        let opf = build_content_opf(&book);
        assert!(opf.contains(
            "id=\"chapter-001\" href=\"text/chapter-001-one.xhtml\" media-type=\"application/xhtml+xml\" properties=\"mathml\""
        ));
    }

    #[test]
    fn content_opf_omits_mathml_property_without_math() {
        let opf = build_content_opf(&sample_book());
        assert!(!opf.contains("properties=\"mathml\""));
    }

    #[test]
    fn cover_page_is_omitted_when_cover_image_appears_in_a_chapter() {
        let mut book = sample_book();
        book.cover_image = Some("cover.jpg".to_string());
        book.images.push(ImageAsset {
            file_name: "cover.jpg".to_string(),
            media_type: "image/jpeg".to_string(),
            bytes: ImageBytes::Memory(Vec::new()),
        });
        book.chapters[0].xhtml =
            "<html><body><img src=\"../images/cover.jpg\" alt=\"Cover\" /></body></html>"
                .to_string();

        let opf = build_content_opf(&book);
        assert!(!opf.contains("href=\"text/cover.xhtml\""));
        assert!(!opf.contains("idref=\"cover\""));
        assert!(opf.contains("properties=\"cover-image\""));

        let mut unused_cover = sample_book();
        unused_cover.cover_image = Some("cover.jpg".to_string());
        let opf_with_cover_page = build_content_opf(&unused_cover);
        assert!(opf_with_cover_page.contains("href=\"text/cover.xhtml\""));
        assert!(opf_with_cover_page.contains("idref=\"cover\""));
    }

    #[test]
    fn stylesheet_respects_reader_settings_and_wide_tables() {
        let css = book_css();
        assert!(css.contains("text-align: start"));
        assert!(css.contains("hyphens: auto"));
        assert!(css.contains(":lang(ja)"));
        assert!(css.contains("hyphens: none"));
        assert!(css.contains("@media (max-width: 480px)"));
        assert!(css.contains("border-inline-start"));
        assert!(!css.contains("Georgia"));
        assert!(!css.contains("#f5f5f5"));
        assert!(!css.contains("100vh"));
    }

    #[test]
    fn rtl_reflowable_book_sets_spine_direction() {
        let mut book = sample_book();
        book.page_progression_direction = PageProgressionDirection::RightToLeft;
        let rtl_opf = build_content_opf(&book);
        assert!(rtl_opf.contains("page-progression-direction=\"rtl\""));

        let ltr_opf = build_content_opf(&sample_book());
        assert!(!ltr_opf.contains("page-progression-direction"));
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
    fn spooled_image_assets_are_streamed_into_the_epub() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let destination = directory.path().join("book.epub");
        let mut spool = tempfile::NamedTempFile::new().expect("spool should be created");
        spool
            .write_all(b"unrelated prefix")
            .expect("prefix should be written");
        let offset = spool.stream_position().expect("position should be known");
        let payload = b"\xff\xd8spooled image payload";
        spool.write_all(payload).expect("payload should be written");
        spool.flush().expect("spool should flush");

        let mut book = sample_book();
        book.images.push(ImageAsset {
            file_name: "page-0001.jpg".to_string(),
            media_type: "image/jpeg".to_string(),
            bytes: ImageBytes::Spooled {
                file: Arc::new(spool),
                offset,
                length: payload.len() as u64,
            },
        });
        package_and_publish(
            &book,
            &destination,
            |_| Ok::<(), BaegunError>(()),
            || Ok(()),
        )
        .expect("spooled image book should publish");

        let mut archive = ZipArchive::new(File::open(&destination).expect("EPUB should exist"))
            .expect("EPUB should be readable");
        let mut entry = archive
            .by_name("OEBPS/images/page-0001.jpg")
            .expect("image entry should exist");
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .expect("image entry should read");
        assert_eq!(bytes, payload);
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
