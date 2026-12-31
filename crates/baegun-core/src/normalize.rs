use crate::captions::group_captions;
use crate::errors::{BaegunError, Result};
use crate::language;
use crate::line_layout::prepare_markdown;
use crate::math::{escape_currency_dollars, render_math};
use crate::models::{
    BookExtras, BookMetadata, ConvertConfig, ImageAsset, ImageBytes, MistralOcrResponse, OcrPage,
    OcrTable, PageProgressionDirection, RenderedBook, RenderedChapter, TableFormat,
};
use crate::notes::FootnoteStore;
use crate::page_text::join_pages;
use crate::sanitize::{escape_xml_attribute, html_event_is_known_element, sanitize_xhtml_fragment};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use pulldown_cmark::{html, CowStr, Event, Options, Parser};
use regex::{NoExpand, Regex};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

const MAX_OCR_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_OCR_IMAGE_ENCODED_BYTES: usize = 90 * 1024 * 1024;

pub fn normalize_to_rendered_book(
    payload: &MistralOcrResponse,
    cfg: &ConvertConfig,
    metadata: &BookMetadata,
    source_pdf: &Path,
    source_hash: &str,
) -> Result<RenderedBook> {
    let mut pages = payload.pages.clone();
    pages.sort_by_key(|page| page.index);

    if cfg.comic_mode {
        return normalize_comic_to_rendered_book(&pages, cfg, metadata, source_pdf, source_hash);
    }

    let extracted_images = extract_images(&pages, cfg.include_images)?;
    let language = language::resolve(&cfg.language, metadata.language.as_deref());
    let allowed_image_paths = allowed_image_paths(&extracted_images.images);

    let mut page_markdown = Vec::new();
    for (position, page) in pages.iter().enumerate() {
        let mut markdown = page.markdown.clone();

        markdown = strip_header_footer(markdown, page.header.as_deref(), page.footer.as_deref());
        markdown = replace_table_placeholders(markdown, page, cfg.table_format);

        if cfg.include_images {
            let page_map = extracted_images.page_maps.get(&page.index);
            markdown = replace_image_placeholders(markdown, page_map);
        } else {
            markdown = strip_markdown_images(markdown);
        }

        let trimmed = markdown.trim();
        if !trimmed.is_empty() {
            let marker = page_break_marker(position + 1, &page_label(page));
            page_markdown.push(format!("{marker}\n\n{trimmed}"));
        }
    }

    let mut page_markdown = merge_continued_tables_across_pages(page_markdown);
    let mut notes = FootnoteStore::new();
    notes.extract_from_pages(&mut page_markdown);
    notes.tokenize_references(&mut page_markdown);

    let full_markdown = normalize_scene_breaks(join_pages(&pages, &mut page_markdown));
    let full_markdown = apply_image_descriptions(full_markdown);
    let chapter_drafts = split_into_chapters(&full_markdown);

    if chapter_drafts.is_empty() {
        return Err(BaegunError::ocr_schema(
            "No readable content found after OCR normalization.",
        ));
    }

    let mut slug_counts: HashMap<String, usize> = HashMap::new();
    let mut chapters = Vec::with_capacity(chapter_drafts.len());

    for (index, (title, markdown)) in chapter_drafts.into_iter().enumerate() {
        let base_slug = slugify(&title);
        let counter = slug_counts.entry(base_slug.clone()).or_insert(0);
        *counter += 1;
        let unique_slug = if *counter == 1 {
            base_slug.clone()
        } else {
            format!("{base_slug}-{}", *counter)
        };

        let file_name = format!("chapter-{:03}-{unique_slug}.xhtml", index + 1);
        let html_fragment = render_markdown_to_html(&markdown, &allowed_image_paths);
        let html_fragment = notes.resolve_chapter_html(html_fragment, index + 1, |note_markdown| {
            render_markdown_to_html(note_markdown, &allowed_image_paths)
        });
        let xhtml = wrap_xhtml_document(&title, &language, &html_fragment);

        chapters.push(RenderedChapter {
            id: format!("chapter-{:03}", index + 1),
            title,
            file_name,
            markdown,
            xhtml,
        });
    }

    let title = cfg
        .title
        .clone()
        .or_else(|| metadata.title.clone())
        .or_else(|| chapters.first().map(|chapter| chapter.title.clone()))
        .unwrap_or_else(|| sanitize_file_stem(source_pdf));

    let page_progression_direction = if is_rtl_language(&language) {
        PageProgressionDirection::RightToLeft
    } else {
        PageProgressionDirection::LeftToRight
    };
    Ok(RenderedBook {
        title,
        author: cfg.author.clone().or_else(|| metadata.author.clone()),
        language,
        publisher: cfg.publisher.clone().or_else(|| metadata.publisher.clone()),
        description: metadata.description.clone(),
        subjects: metadata.subjects.clone(),
        year: metadata.year.clone(),
        isbn: metadata.isbn.clone(),
        source_hash: source_hash.to_owned(),
        chapters,
        images: extracted_images.images,
        cover_image: extracted_images.cover_image,
        fixed_layout: false,
        page_progression_direction,
        warnings: extracted_images.warnings,
        extras: BookExtras::default(),
    })
}

fn normalize_comic_to_rendered_book(
    pages: &[OcrPage],
    cfg: &ConvertConfig,
    metadata: &BookMetadata,
    source_pdf: &Path,
    source_hash: &str,
) -> Result<RenderedBook> {
    let extracted_images = extract_images(pages, true)?;
    let language = language::resolve(&cfg.language, metadata.language.as_deref());

    if extracted_images.images.is_empty() {
        return Err(BaegunError::ocr_schema(
            "Comic mode requires OCR image payloads, but no images were found.",
        ));
    }

    let empty_page_map = HashMap::new();
    let empty_page_areas = HashMap::new();
    let mut chapters = Vec::new();
    for page in pages {
        let page_map = extracted_images
            .page_maps
            .get(&page.index)
            .unwrap_or(&empty_page_map);
        let page_areas = extracted_images
            .page_areas
            .get(&page.index)
            .unwrap_or(&empty_page_areas);
        let page_number = page.index + 1;
        let title = format!("Page {page_number}");
        let chapter_number = chapters.len() + 1;
        let file_name = format!("chapter-{chapter_number:03}-page-{page_number:03}.xhtml");
        let id = format!("chapter-{chapter_number:03}");

        if let Some(image_path) = resolve_comic_page_image_path(page, page_map, page_areas) {
            chapters.push(RenderedChapter {
                id,
                title: title.clone(),
                file_name,
                markdown: format!("![{title}]({image_path})"),
                xhtml: render_comic_page_xhtml(&title, &language, &image_path),
            });
            continue;
        }

        let markdown = strip_markdown_images(page.markdown.clone())
            .trim()
            .to_owned();
        let html_fragment = render_markdown_to_html(&markdown, &HashSet::new());
        chapters.push(RenderedChapter {
            id,
            title: title.clone(),
            file_name,
            markdown,
            xhtml: wrap_xhtml_document(&title, &language, &html_fragment),
        });
    }

    if chapters.is_empty() {
        return Err(BaegunError::ocr_schema(
            "Comic mode could not map any page images from OCR output.",
        ));
    }

    let title = cfg
        .title
        .clone()
        .or_else(|| metadata.title.clone())
        .unwrap_or_else(|| sanitize_file_stem(source_pdf));

    let page_progression_direction = if is_rtl_language(&language) {
        PageProgressionDirection::RightToLeft
    } else {
        PageProgressionDirection::LeftToRight
    };
    Ok(RenderedBook {
        title,
        author: cfg.author.clone().or_else(|| metadata.author.clone()),
        language,
        publisher: cfg.publisher.clone().or_else(|| metadata.publisher.clone()),
        description: metadata.description.clone(),
        subjects: metadata.subjects.clone(),
        year: metadata.year.clone(),
        isbn: metadata.isbn.clone(),
        source_hash: source_hash.to_owned(),
        chapters,
        images: extracted_images.images,
        cover_image: extracted_images.cover_image,
        fixed_layout: false,
        page_progression_direction,
        warnings: extracted_images.warnings,
        extras: BookExtras::default(),
    })
}

fn allowed_image_paths(images: &[ImageAsset]) -> HashSet<String> {
    images
        .iter()
        .map(|image| format!("../images/{}", image.file_name))
        .collect()
}

struct ExtractedImages {
    images: Vec<ImageAsset>,
    page_maps: HashMap<usize, HashMap<String, String>>,
    page_areas: HashMap<usize, HashMap<String, u64>>,
    cover_image: Option<String>,
    warnings: Vec<String>,
}

fn extract_images(pages: &[OcrPage], include_images: bool) -> Result<ExtractedImages> {
    let first_page_index = pages.first().map(|page| page.index);

    let mut images = Vec::new();
    let mut page_maps: HashMap<usize, HashMap<String, String>> = HashMap::new();
    let mut page_areas: HashMap<usize, HashMap<String, u64>> = HashMap::new();
    let mut cover_image = None;
    let mut used_filenames = HashSet::new();
    let mut skipped_count = 0_usize;
    let mut skipped_pages: Vec<usize> = Vec::new();

    for page in pages {
        let mut seen_placeholders = HashSet::new();
        let mut unresolved_ids = HashSet::new();

        for (index, image) in page.images.iter().enumerate() {
            if seen_placeholders.contains(&image.id) {
                continue;
            }

            let is_cover_candidate = cover_image.is_none() && Some(page.index) == first_page_index;
            if !include_images && !is_cover_candidate {
                continue;
            }

            let Some(encoded) = image.image_base64.as_deref() else {
                if include_images {
                    unresolved_ids.insert(image.id.clone());
                }
                continue;
            };

            if encoded.len() > MAX_OCR_IMAGE_ENCODED_BYTES {
                if include_images {
                    unresolved_ids.insert(image.id.clone());
                }
                continue;
            }

            let Ok(bytes) = decode_ocr_image_base64(encoded) else {
                if include_images {
                    unresolved_ids.insert(image.id.clone());
                }
                continue;
            };
            if bytes.is_empty() || bytes.len() > MAX_OCR_IMAGE_BYTES {
                if include_images {
                    unresolved_ids.insert(image.id.clone());
                }
                continue;
            }

            // Only accept raster formats that we can identify and decode. The OCR
            // filename and data-URI type are untrusted hints, not authority.
            let Ok((media_type, extension, _, _)) = crate::cbz::inspect_image(&bytes) else {
                if include_images {
                    unresolved_ids.insert(image.id.clone());
                }
                continue;
            };

            let area = image_bytes_area(&bytes);
            page_areas
                .entry(page.index)
                .or_default()
                .insert(image.id.clone(), area);
            let file_extension = matching_image_extension(&image.id, media_type, extension);
            let file_name = unique_asset_name(
                &image.id,
                page.index,
                index,
                &file_extension,
                &mut used_filenames,
            );

            if include_images {
                page_maps
                    .entry(page.index)
                    .or_default()
                    .insert(image.id.clone(), format!("../images/{file_name}"));
            }
            if is_cover_candidate {
                cover_image = Some(file_name.clone());
            }
            seen_placeholders.insert(image.id.clone());
            unresolved_ids.remove(&image.id);

            images.push(ImageAsset {
                file_name,
                media_type: media_type.to_owned(),
                bytes: ImageBytes::Memory(bytes),
            });
        }

        if !unresolved_ids.is_empty() {
            skipped_count += unresolved_ids.len();
            let page_number = page.index + 1;
            if skipped_pages.last().copied() != Some(page_number) {
                skipped_pages.push(page_number);
            }
        }
    }

    let warnings = if skipped_count == 0 {
        Vec::new()
    } else {
        let pictures = if skipped_count == 1 {
            "picture"
        } else {
            "pictures"
        };
        let pages_word = if skipped_pages.len() == 1 {
            "page"
        } else {
            "pages"
        };
        let page_list = skipped_pages
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        vec![format!(
            "Skipped {skipped_count} OCR {pictures} on {pages_word} {page_list}: missing, invalid, or unsupported image data."
        )]
    };

    Ok(ExtractedImages {
        images,
        page_maps,
        page_areas,
        cover_image,
        warnings,
    })
}

fn decode_ocr_image_base64(encoded: &str) -> std::result::Result<Vec<u8>, base64::DecodeError> {
    let trimmed = encoded.trim();

    let payload = if let Some((metadata, data)) = trimmed.split_once(',') {
        let lowered_metadata = metadata.to_ascii_lowercase();
        if lowered_metadata.starts_with("data:") && lowered_metadata.contains(";base64") {
            data
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if payload.bytes().any(|byte| byte.is_ascii_whitespace()) {
        let compact = payload
            .chars()
            .filter(|ch| !ch.is_ascii_whitespace())
            .collect::<String>();
        BASE64.decode(compact.as_bytes())
    } else {
        BASE64.decode(payload)
    }
}

fn page_label(page: &OcrPage) -> String {
    let footer = page
        .footer
        .as_deref()
        .map(str::trim)
        .filter(|value| is_simple_page_label(value));
    footer
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| (page.index + 1).to_string())
}

fn is_simple_page_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 12
        && (value.chars().all(|ch| ch.is_ascii_digit())
            || value.chars().all(|ch| {
                matches!(
                    ch.to_ascii_lowercase(),
                    'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'
                )
            }))
}

fn page_break_marker(position: usize, label: &str) -> String {
    format!(
        "<span epub:type=\"pagebreak\" role=\"doc-pagebreak\" id=\"page-{position:03}\" aria-label=\"{}\"></span>",
        xml_escape(label)
    )
}

fn is_page_break_marker_line(line: &str) -> bool {
    line.trim_start()
        .starts_with("<span epub:type=\"pagebreak\"")
}

const PAGEBREAK_MARKER_PATTERN: &str =
    r#"(?is)<span\b[^>]*\bepub:type="pagebreak"[^>]*>(?:\s*</span>)?"#;

/// Joins a table that ends one page with a table that begins the next page.
/// Rows in the second table are data, so only repeated leading header rows are
/// dropped; identical data rows are never removed.
fn merge_continued_tables_across_pages(mut pages: Vec<String>) -> Vec<String> {
    let Ok(table_re) = Regex::new(r"(?is)<table(?:\s[^>]*)?>.*?</table>") else {
        return pages;
    };
    let Ok(marker_re) = Regex::new(PAGEBREAK_MARKER_PATTERN) else {
        return pages;
    };

    let mut index = 0_usize;
    while index + 1 < pages.len() {
        let Some((first_start, first_end)) =
            trailing_table_range(&pages[index], &table_re, &marker_re)
        else {
            index += 1;
            continue;
        };
        let Some((second_start, second_end)) =
            leading_table_range(&pages[index + 1], &table_re, &marker_re)
        else {
            index += 1;
            continue;
        };
        let Some(merged) = merge_table_html(
            &pages[index][first_start..first_end],
            &pages[index + 1][second_start..second_end],
        ) else {
            index += 1;
            continue;
        };

        let prefix = pages[index][..first_start].to_owned();
        let suffix = pages[index][first_end..].to_owned();
        let next_remaining = format!(
            "{}{}",
            &pages[index + 1][..second_start],
            &pages[index + 1][second_end..]
        );

        if only_markers_and_whitespace(&next_remaining, &marker_re) {
            // The next page held only the continued table and its page marker(s).
            // Move any markers before the merged table and drop the now-empty page
            // so a table continuing over several pages can keep joining.
            let markers = next_remaining.trim();
            let mut combined = String::with_capacity(prefix.len() + merged.len() + suffix.len());
            combined.push_str(&prefix);
            if !markers.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push_str("\n\n");
                } else if combined.ends_with('\n') && !combined.ends_with("\n\n") {
                    combined.push('\n');
                }
                combined.push_str(markers);
                combined.push_str("\n\n");
            }
            combined.push_str(&merged);
            combined.push_str(&suffix);
            pages[index] = combined;
            pages.remove(index + 1);
        } else {
            pages[index] = format!("{prefix}{merged}{suffix}");
            pages[index + 1] = next_remaining;
            index += 1;
        }
    }

    pages
}

fn trailing_table_range(page: &str, table_re: &Regex, marker_re: &Regex) -> Option<(usize, usize)> {
    let last = table_re.find_iter(page).last()?;
    only_markers_and_whitespace(&page[last.end()..], marker_re)
        .then_some((last.start(), last.end()))
}

fn leading_table_range(page: &str, table_re: &Regex, marker_re: &Regex) -> Option<(usize, usize)> {
    let start = marker_and_whitespace_prefix_len(page, marker_re);
    let table = table_re.find(&page[start..])?;
    (table.start() == 0).then_some((start, start + table.end()))
}

fn only_markers_and_whitespace(text: &str, marker_re: &Regex) -> bool {
    marker_and_whitespace_prefix_len(text, marker_re) == text.len()
}

fn marker_and_whitespace_prefix_len(text: &str, marker_re: &Regex) -> usize {
    let mut position = 0_usize;
    loop {
        let rest = &text[position..];
        let trimmed = rest.trim_start();
        position += rest.len() - trimmed.len();
        let Some(marker) = marker_re.find(trimmed) else {
            break;
        };
        if marker.start() != 0 {
            break;
        }
        position += marker.end();
    }
    position
}

fn merge_table_html(first: &str, second: &str) -> Option<String> {
    let first_rows = table_rows(first);
    let second_rows = table_rows(second);
    if first_rows.is_empty() || second_rows.is_empty() {
        return None;
    }

    let first_header_rows = leading_th_only_row_count(&first_rows);
    let dropped_rows = if first_header_rows > 0 {
        let second_header_rows = leading_th_only_row_count(&second_rows);
        if second_header_rows != first_header_rows
            || !normalized_rows_equal(
                &first_rows[..first_header_rows],
                &second_rows[..second_header_rows],
            )
        {
            return None;
        }
        second_header_rows
    } else {
        // A table without a <th> header row keeps the previous behaviour:
        // it joins only when its first row matches the previous table's first row.
        if normalize_table_row(&first_rows[0]) != normalize_table_row(&second_rows[0]) {
            return None;
        }
        1
    };

    let extra_rows = &second_rows[dropped_rows..];
    if extra_rows.is_empty() {
        return Some(first.to_owned());
    }

    let lower = first.to_ascii_lowercase();
    let insert_at = lower.rfind("</tbody").or_else(|| lower.rfind("</table"))?;
    let mut merged = String::with_capacity(first.len() + second.len());
    merged.push_str(&first[..insert_at]);
    for row in extra_rows {
        merged.push_str(row);
    }
    merged.push_str(&first[insert_at..]);
    Some(merged)
}

fn leading_th_only_row_count(rows: &[String]) -> usize {
    rows.iter().take_while(|row| is_th_only_row(row)).count()
}

fn is_th_only_row(row: &str) -> bool {
    let lower = row.to_ascii_lowercase();
    lower.contains("<th") && !lower.contains("<td")
}

fn normalized_rows_equal(first: &[String], second: &[String]) -> bool {
    first.len() == second.len()
        && first
            .iter()
            .zip(second)
            .all(|(left, right)| normalize_table_row(left) == normalize_table_row(right))
}

fn table_rows(table: &str) -> Vec<String> {
    let Ok(row_re) = Regex::new(r"(?is)<tr(?:\s[^>]*)?>.*?</tr>") else {
        return Vec::new();
    };
    row_re
        .find_iter(table)
        .map(|row| row.as_str().to_owned())
        .collect()
}

fn normalize_table_row(row: &str) -> String {
    row.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn strip_header_footer(mut markdown: String, header: Option<&str>, footer: Option<&str>) -> String {
    if let Some(header_text) = header.map(str::trim).filter(|value| !value.is_empty()) {
        let trimmed_start = markdown.trim_start().to_owned();
        if trimmed_start.starts_with(header_text) {
            markdown = trimmed_start
                .strip_prefix(header_text)
                .unwrap_or(&trimmed_start)
                .trim_start_matches('\n')
                .to_owned();
        }
    }

    if let Some(footer_text) = footer.map(str::trim).filter(|value| !value.is_empty()) {
        let trimmed_end = markdown.trim_end().to_owned();
        if trimmed_end.ends_with(footer_text) {
            markdown = trimmed_end
                .strip_suffix(footer_text)
                .unwrap_or(&trimmed_end)
                .trim_end_matches('\n')
                .to_owned();
        }
    }

    markdown
}

fn replace_table_placeholders(
    mut markdown: String,
    page: &OcrPage,
    table_format: TableFormat,
) -> String {
    for (index, table) in page.tables.iter().enumerate() {
        let replacement = match table_format {
            TableFormat::Html => table
                .html
                .clone()
                .or_else(|| table.content.clone())
                .or_else(|| table.markdown.clone()),
            TableFormat::Markdown => table
                .markdown
                .clone()
                .or_else(|| table.content.clone())
                .or_else(|| table.html.clone()),
        };

        let Some(content) = replacement.filter(|value| !value.trim().is_empty()) else {
            continue;
        };

        let identifiers = collect_table_identifiers(table, page.index, index);
        for identifier in identifiers {
            markdown = replace_table_reference(markdown, &identifier, &content);
        }
    }

    markdown
}

fn collect_table_identifiers(table: &OcrTable, page_index: usize, index: usize) -> Vec<String> {
    let mut identifiers = Vec::new();

    let mut push_unique = |value: Option<&str>| {
        let Some(raw) = value else {
            return;
        };

        let candidate = raw.trim();
        if candidate.is_empty() {
            return;
        }

        if !identifiers.iter().any(|existing| existing == candidate) {
            identifiers.push(candidate.to_owned());
        }
    };

    push_unique(table.id.as_deref());
    push_unique(table.extra.get("table_id").and_then(|value| value.as_str()));
    push_unique(table.extra.get("id").and_then(|value| value.as_str()));
    push_unique(
        table
            .extra
            .get("file_name")
            .and_then(|value| value.as_str()),
    );
    push_unique(table.extra.get("path").and_then(|value| value.as_str()));
    push_unique(
        table
            .extra
            .get("placeholder")
            .and_then(|value| value.as_str()),
    );

    let fallback = format!("tbl-{page_index}-{index}.html");
    if !identifiers.iter().any(|existing| existing == &fallback) {
        identifiers.push(fallback);
    }

    identifiers
}

fn replace_table_reference(markdown: String, table_id: &str, content: &str) -> String {
    let escaped_id = regex::escape(table_id);
    let replacement = format!("\n{content}\n");

    let patterns = [
        format!(
            r#"!?\[[^\]]*\]\(\s*(?:\./)?{escaped_id}(?:#[^\s\)"']+)?(?:\s+(?:"[^"]*"|'[^']*'))?\s*\)"#
        ),
        format!(r"<\s*(?:\./)?{escaped_id}\s*>"),
        format!(r"(?m)^\s*\[\s*(?:\./)?{escaped_id}\s*\]\s*$"),
        format!(r"(?m)^\s*(?:\./)?{escaped_id}\s*$"),
    ];

    let mut updated = markdown;
    for pattern in patterns {
        if let Ok(regex) = Regex::new(&pattern) {
            // A plain string would expand "$12" in a price as a capture group.
            updated = regex
                .replace_all(&updated, NoExpand(&replacement))
                .to_string();
        }
    }

    updated
}

fn replace_image_placeholders(
    markdown: String,
    image_map: Option<&HashMap<String, String>>,
) -> String {
    let mut output = String::with_capacity(markdown.len());
    let mut rest = markdown.as_str();

    while let Some(start) = rest.find("![") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];

        let Some(alt_end) = after.find(']') else {
            output.push_str("![");
            rest = after;
            continue;
        };
        let alt = &after[..alt_end];
        let after_alt = &after[alt_end + 1..];
        if !after_alt.starts_with('(') {
            output.push_str("![");
            output.push_str(&after[..=alt_end]);
            rest = after_alt;
            continue;
        }

        let inner = &after_alt[1..];
        let mut depth = 1_usize;
        let mut end = None;
        for (index, ch) in inner.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = end else {
            output.push_str("![");
            output.push_str(&after[..=alt_end]);
            output.push('(');
            rest = inner;
            continue;
        };

        let inner_text = &inner[..close];
        let target = inner_text.trim();
        let mapped = image_map.and_then(|map| lookup_image_target(map, target));

        if let Some(relative_path) = mapped {
            output.push_str("![");
            output.push_str(alt);
            output.push_str("](");
            output.push_str(relative_path);
            output.push(')');
        } else if is_remote_image_target(target) {
            // Remote and inline image references are left for the XHTML
            // sanitizer to remove; a local relative target that was not
            // extracted is an unresolved OCR placeholder and must not reach
            // the book as a broken image.
            output.push_str("![");
            output.push_str(alt);
            output.push_str("](");
            output.push_str(inner_text);
            output.push(')');
        }

        rest = &inner[close + 1..];
    }

    output.push_str(rest);
    output
}

fn lookup_image_target<'a>(
    image_map: &'a HashMap<String, String>,
    target: &str,
) -> Option<&'a String> {
    if let Some(mapped) = image_map.get(target) {
        return Some(mapped);
    }

    for separator in [" \"", " '"] {
        if let Some((id, _)) = target.split_once(separator) {
            if let Some(mapped) = image_map.get(id.trim()) {
                return Some(mapped);
            }
        }
    }

    None
}

fn is_remote_image_target(target: &str) -> bool {
    let lowered = target.to_ascii_lowercase();
    lowered.starts_with("http://")
        || lowered.starts_with("https://")
        || lowered.starts_with("//")
        || lowered.starts_with("data:")
}

fn apply_image_descriptions(markdown: String) -> String {
    let captions = collect_image_captions(&markdown);
    let Ok(image_re) = Regex::new(r"!\[([^\]]*)\]\(([^)]+)\)") else {
        return markdown;
    };
    image_re
        .replace_all(&markdown, |captures: &regex::Captures<'_>| {
            let existing_alt = captures.get(1).map(|value| value.as_str()).unwrap_or("");
            let target = captures.get(2).map(|value| value.as_str()).unwrap_or("");
            let caption = captions.get(target.trim());
            let alt = if let Some(caption) = caption {
                caption.clone()
            } else if is_placeholder_image_alt(existing_alt, target) {
                String::new()
            } else {
                existing_alt.to_owned()
            };
            format!("![{alt}]({target})")
        })
        .to_string()
}

fn collect_image_captions(markdown: &str) -> HashMap<String, String> {
    let Ok(image_line_re) = Regex::new(r"^\s*!\[[^\]]*\]\(([^)]+)\)\s*$") else {
        return HashMap::new();
    };
    let Ok(caption_label_re) = Regex::new(
        r"(?i)^(figure\.?|fig\.?|plate|illustration|diagram|chart|map|photo(?:graph)?|abbildung|abb\.?|bild|tafel|figura|figur|afbeelding|figuur)(?:(?:\s+((?-i:[IVXLCDM]+)|[A-Za-z]?\d+(?:[.\-]\d+)*(?:[A-Za-z]+)?)\b)|[:.])",
    ) else {
        return HashMap::new();
    };

    let lines = markdown.lines().collect::<Vec<_>>();
    let mut captions = HashMap::new();
    let mut index = 0_usize;
    while index < lines.len() {
        let Some(captures) = image_line_re.captures(lines[index]) else {
            index += 1;
            continue;
        };
        let Some(target) = captures
            .get(1)
            .map(|value| value.as_str().trim().to_owned())
        else {
            index += 1;
            continue;
        };
        let mut cursor = index + 1;
        while cursor < lines.len() && lines[cursor].trim().is_empty() {
            cursor += 1;
        }
        if cursor >= lines.len() {
            break;
        }
        let caption_start = lines[cursor].trim();
        let Some(label_captures) = caption_label_re.captures(caption_start) else {
            index += 1;
            continue;
        };
        let label = caption_label_text(&label_captures);
        while cursor < lines.len() && !lines[cursor].trim().is_empty() {
            cursor += 1;
        }
        let cleaned = clean_markdown_alt_text(&label);
        if !cleaned.is_empty() {
            captions.insert(target, cleaned);
        }
        index = cursor;
    }
    captions
}

fn caption_label_text(captures: &regex::Captures<'_>) -> String {
    let mut label = captures
        .get(1)
        .map(|value| value.as_str().trim().to_owned())
        .unwrap_or_default();
    if let Some(number) = captures.get(2) {
        let number = number.as_str().trim().trim_end_matches(['.', '-']);
        if !number.is_empty() {
            label.push(' ');
            label.push_str(number);
        }
    }
    label
}

fn clean_markdown_alt_text(text: &str) -> String {
    text.replace(['[', ']'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
}

fn is_placeholder_image_alt(alt: &str, target: &str) -> bool {
    let alt = alt.trim();
    if alt.is_empty() {
        return true;
    }
    let target_name = target.rsplit('/').next().unwrap_or(target).trim();
    if alt.eq_ignore_ascii_case(target_name) {
        return true;
    }
    let lowered = alt.to_ascii_lowercase();
    [
        ".jpeg", ".jpg", ".png", ".gif", ".webp", ".bmp", ".svg", ".tif", ".tiff",
    ]
    .iter()
    .any(|extension| lowered.ends_with(extension))
}

fn strip_markdown_images(markdown: String) -> String {
    let Ok(regex) = Regex::new(r"!\[[^\]]*\]\([^\)]+\)") else {
        return markdown;
    };
    regex.replace_all(&markdown, "").to_string()
}

fn resolve_comic_page_image_path(
    page: &OcrPage,
    image_map: &HashMap<String, String>,
    image_areas: &HashMap<String, u64>,
) -> Option<String> {
    let mut best: Option<(u64, &str)> = None;
    for image in &page.images {
        // An ID without a payload can also appear on an earlier page.
        if image.image_base64.is_none() {
            continue;
        }
        let Some(mapped) = image_map.get(&image.id) else {
            continue;
        };
        let area = image_areas.get(&image.id).copied().unwrap_or(0);
        if best.is_none_or(|(best_area, _)| area > best_area) {
            best = Some((area, mapped.as_str()));
        }
    }
    // Markdown paths alone cannot identify an image belonging to this page.
    best.map(|(_, mapped)| mapped.to_owned())
}

fn image_bytes_area(bytes: &[u8]) -> u64 {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return u64::from(width) * u64::from(height);
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        return jpeg_dimensions(bytes)
            .map(|(width, height)| u64::from(width) * u64::from(height))
            .unwrap_or(0);
    }
    0
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut index = 2;
    while index + 4 <= bytes.len() {
        if bytes[index] != 0xff {
            return None;
        }
        while index < bytes.len() && bytes[index] == 0xff {
            index += 1;
        }
        let marker = *bytes.get(index)?;
        index += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(index)?,
            *bytes.get(index + 1)?,
        ]));
        if length < 2 || index + length > bytes.len() {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
        );
        if is_sof && length >= 7 {
            let height = u16::from_be_bytes([bytes[index + 3], bytes[index + 4]]);
            let width = u16::from_be_bytes([bytes[index + 5], bytes[index + 6]]);
            if width > 0 && height > 0 {
                return Some((u32::from(width), u32::from(height)));
            }
        }
        index += length;
    }
    None
}

fn split_into_chapters(markdown: &str) -> Vec<(String, String)> {
    if markdown.trim().is_empty() {
        return Vec::new();
    }

    let lines: Vec<&str> = markdown.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let heading_candidates = collect_heading_candidates(&lines);
    let selected = choose_split_boundaries(&heading_candidates);
    let mut boundaries = if selected.is_empty() {
        collect_chapter_line_boundaries(&lines)
            .into_iter()
            .map(PreparedBoundary::from_plain)
            .collect::<Vec<_>>()
    } else {
        coalesce_boundaries(&lines, &heading_candidates, selected)
    };

    if boundaries.is_empty() {
        return vec![(String::from("Document"), markdown.trim().to_owned())];
    }

    boundaries.sort_by_key(|boundary| boundary.start_line);
    for boundary in &mut boundaries {
        boundary.start_line = pagebreak_start(&lines, boundary.start_line);
    }
    boundaries.dedup_by_key(|boundary| boundary.start_line);

    let mut chapters: Vec<(String, String)> = Vec::new();

    let first_start = boundaries[0].start_line;
    if first_start > 0 {
        let chunk = lines[0..first_start].join("\n");
        let chunk = chunk.trim();
        if !chunk.is_empty() {
            let preamble_title = heading_candidates
                .iter()
                .find(|candidate| candidate.start_line < first_start)
                .map(|candidate| candidate.title.clone())
                .unwrap_or_else(|| String::from("Introduction"));
            chapters.push((preamble_title, chunk.to_owned()));
        }
    }

    for (index, boundary) in boundaries.iter().enumerate() {
        let next_start = boundaries
            .get(index + 1)
            .map(|next| next.start_line)
            .unwrap_or(lines.len());
        let chunk = chapter_markdown(&lines, boundary, next_start);
        if !chunk.is_empty() {
            chapters.push((boundary.title.clone(), chunk));
        }
    }

    if chapters.is_empty() {
        return vec![(String::from("Document"), markdown.trim().to_owned())];
    }

    chapters
}

fn pagebreak_start(lines: &[&str], start_line: usize) -> usize {
    let mut start = start_line;
    loop {
        if start >= 2
            && lines[start - 1].trim().is_empty()
            && is_page_break_marker_line(lines[start - 2])
        {
            start -= 2;
            continue;
        }
        if start >= 1 && is_page_break_marker_line(lines[start - 1]) {
            start -= 1;
            continue;
        }
        break;
    }
    start
}

#[derive(Debug, Clone)]
struct ChapterBoundary {
    start_line: usize,
    end_line: usize,
    level: u8,
    title: String,
}

#[derive(Debug, Clone)]
struct PreparedBoundary {
    start_line: usize,
    consumed_end: usize,
    title: String,
    replacement: Option<String>,
}

impl PreparedBoundary {
    fn from_plain(boundary: ChapterBoundary) -> Self {
        Self {
            start_line: boundary.start_line,
            consumed_end: boundary.end_line,
            title: boundary.title,
            replacement: None,
        }
    }
}

fn collect_heading_candidates(lines: &[&str]) -> Vec<ChapterBoundary> {
    let mut boundaries = Vec::new();

    let heading_re = Regex::new(r"^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$").ok();
    let setext_re = Regex::new(r"^\s{0,3}(=+|-+)\s*$").ok();

    let mut index = 0_usize;
    while index < lines.len() {
        let line = lines[index];

        if let Some(regex) = &heading_re {
            if let Some(captures) = regex.captures(line) {
                let level = captures
                    .get(1)
                    .map(|value| value.as_str().len() as u8)
                    .unwrap_or(1);
                let title = captures
                    .get(2)
                    .map(|value| sanitize_heading_title(value.as_str()))
                    .unwrap_or_default();
                if !title.is_empty() {
                    boundaries.push(ChapterBoundary {
                        start_line: index,
                        end_line: index + 1,
                        level,
                        title,
                    });
                    index += 1;
                    continue;
                }
            }
        }

        if index + 1 < lines.len() {
            let current = lines[index].trim();
            if !current.is_empty() {
                if let Some(regex) = &setext_re {
                    if let Some(captures) = regex.captures(lines[index + 1]) {
                        let marker = captures.get(1).map(|value| value.as_str()).unwrap_or("");
                        let level = if marker.starts_with('=') { 1 } else { 2 };
                        let title = sanitize_heading_title(current);
                        if !title.is_empty() {
                            boundaries.push(ChapterBoundary {
                                start_line: index,
                                end_line: index + 2,
                                level,
                                title,
                            });
                            index += 2;
                            continue;
                        }
                    }
                }
            }
        }

        index += 1;
    }

    boundaries
}

fn choose_split_boundaries(candidates: &[ChapterBoundary]) -> Vec<ChapterBoundary> {
    if candidates.is_empty() {
        return Vec::new();
    }

    // Prefer the shallowest heading level that actually repeats, so a single book
    // title does not suppress the chapter headings below it.
    for level in 1..=6_u8 {
        let matching = candidates
            .iter()
            .filter(|boundary| boundary.level == level)
            .cloned()
            .collect::<Vec<_>>();
        if matching.len() >= 2 {
            return matching;
        }
    }

    // A single heading still gives the document a real title/start boundary.
    let shallowest = candidates
        .iter()
        .map(|boundary| boundary.level)
        .min()
        .unwrap_or(1);
    candidates
        .iter()
        .filter(|boundary| boundary.level == shallowest)
        .cloned()
        .collect()
}

fn coalesce_boundaries(
    lines: &[&str],
    all_candidates: &[ChapterBoundary],
    selected: Vec<ChapterBoundary>,
) -> Vec<PreparedBoundary> {
    let mut sorted = selected;
    sorted.sort_by_key(|boundary| boundary.start_line);
    sorted.dedup_by_key(|boundary| boundary.start_line);

    let mut prepared = Vec::with_capacity(sorted.len());
    let mut index = 0_usize;

    while index < sorted.len() {
        let base = sorted[index].clone();
        let mut title = base.title.clone();
        let mut consumed_end = base.end_line;
        let mut absorbed = 0_usize;
        let chapter_like = looks_like_chapter_number(&base.title);

        while let Some(next) = all_candidates
            .iter()
            .find(|candidate| candidate.start_line >= consumed_end)
        {
            if !lines_between_are_blank(lines, consumed_end, next.start_line) {
                break;
            }

            if next.level > base.level && chapter_like {
                let separator = if title.ends_with(':') { " " } else { ": " };
                title = format!("{title}{separator}{}", next.title);
                consumed_end = next.end_line;
                continue;
            }

            break;
        }

        // Same-level adjacent headings (for example a title split over two headings)
        // belong to one title page, not two chapters.
        while let Some(next) = sorted.get(index + absorbed + 1) {
            if next.level != base.level {
                break;
            }
            if next.start_line < consumed_end
                || !lines_between_are_blank(lines, consumed_end, next.start_line)
            {
                break;
            }
            let separator = if chapter_like {
                if title.ends_with(':') {
                    " "
                } else {
                    ": "
                }
            } else {
                " "
            };
            title = format!("{}{}{}", title.trim_end(), separator, next.title.trim());
            consumed_end = next.end_line;
            absorbed += 1;
        }

        let replacement = if title != base.title || consumed_end > base.end_line {
            Some(format!("{} {}", "#".repeat(base.level as usize), title))
        } else {
            None
        };

        prepared.push(PreparedBoundary {
            start_line: base.start_line,
            consumed_end,
            title,
            replacement,
        });
        index += 1 + absorbed;
    }

    prepared
}

fn chapter_markdown(lines: &[&str], boundary: &PreparedBoundary, next_start: usize) -> String {
    if let Some(replacement) = &boundary.replacement {
        let end = next_start.min(lines.len());
        let rest_start = boundary.consumed_end.min(end);
        let rest = lines[rest_start..end].join("\n");
        let rest = rest.trim();
        if rest.is_empty() {
            return replacement.clone();
        }
        return format!("{replacement}\n\n{rest}");
    }

    let end = next_start.min(lines.len());
    let start = boundary.start_line.min(end);
    lines[start..end].join("\n").trim().to_owned()
}

fn lines_between_are_blank(lines: &[&str], from: usize, to: usize) -> bool {
    if from >= to {
        return true;
    }
    lines
        .get(from..to)
        .map(|slice| slice.iter().all(|line| line.trim().is_empty()))
        .unwrap_or(false)
}

static CHAPTER_NUMBER_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)^(?:chapter|part|book|section|kapitel|teil|chapitre|partie|cap[ií]tulo|capitolo|глава|часть)\s+(?:\d+|[ivxlcdm]+|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|first|second|third)\b",
        r"^(?:الفصل|الباب|الجزء)\s+\S+",
        r"^第\s*[0-9零一二三四五六七八九十百千]+\s*[章回节部篇]",
    ]
    .into_iter()
    .filter_map(|pattern| Regex::new(pattern).ok())
    .collect()
});

fn looks_like_chapter_number(title: &str) -> bool {
    CHAPTER_NUMBER_PATTERNS
        .iter()
        .any(|regex| regex.is_match(title.trim()))
}

fn collect_chapter_line_boundaries(lines: &[&str]) -> Vec<ChapterBoundary> {
    let chapter_line_re = Regex::new(r"(?i)^\s*(chapter|part)\s+([0-9ivxlcdm]+)\b.*$").ok();
    let Some(regex) = chapter_line_re else {
        return Vec::new();
    };

    let mut boundaries = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 90 {
            continue;
        }

        if !regex.is_match(trimmed) {
            continue;
        }

        let prev_is_blank = index == 0 || lines[index - 1].trim().is_empty();
        if !prev_is_blank {
            continue;
        }

        boundaries.push(ChapterBoundary {
            start_line: index,
            end_line: index + 1,
            level: 1,
            title: sanitize_heading_title(trimmed),
        });
    }

    if boundaries.len() >= 2 {
        boundaries
    } else {
        Vec::new()
    }
}

fn normalize_scene_breaks(markdown: String) -> String {
    let lines = markdown.lines().collect::<Vec<_>>();
    let mut output = Vec::new();
    let mut index = 0_usize;
    while index < lines.len() {
        if !is_star_break_line(lines[index]) {
            output.push(lines[index]);
            index += 1;
            continue;
        }
        let mut cursor = index;
        let mut star_lines = 0_usize;
        let mut last_star = index;
        while cursor < lines.len() {
            if is_star_break_line(lines[cursor]) {
                star_lines += 1;
                last_star = cursor;
                cursor += 1;
            } else if lines[cursor].trim().is_empty() {
                cursor += 1;
            } else {
                break;
            }
        }
        if star_lines >= 3 {
            if !output.is_empty()
                && !output
                    .last()
                    .is_some_and(|line: &&str| line.trim().is_empty())
            {
                output.push("");
            }
            output.push("---");
            index = last_star + 1;
        } else {
            output.push(lines[index]);
            index += 1;
        }
    }
    output.join("\n")
}

fn is_star_break_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|character| character == '*' || character.is_whitespace())
        && trimmed.chars().any(|character| character == '*')
}

fn sanitize_heading_title(value: &str) -> String {
    value.trim().trim_matches('#').trim().to_owned()
}

fn render_markdown_to_html(markdown: &str, allowed_images: &HashSet<String>) -> String {
    let markdown = escape_currency_dollars(markdown);
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_MATH);

    let markdown = prepare_markdown(&markdown);
    let mut math_depth = 0;
    let parser = Parser::new_ext(&markdown, options).map(|event| match event {
        Event::InlineMath(tex) => Event::InlineHtml(CowStr::from(render_math(&tex, false))),
        Event::DisplayMath(tex) => Event::InlineHtml(CowStr::from(render_math(&tex, true))),
        Event::Html(text) | Event::InlineHtml(text)
            if !html_event_is_known_element(&text, &mut math_depth) =>
        {
            Event::Text(text)
        }
        Event::End(pulldown_cmark::TagEnd::HtmlBlock | pulldown_cmark::TagEnd::Paragraph) => {
            math_depth = 0;
            event
        }
        other => other,
    });
    let mut html_output = String::new();
    html::push_html(&mut html_output, parser);
    let html_output = group_captions(html_output);
    sanitize_xhtml_fragment(&html_output, allowed_images)
}

fn is_rtl_language(language: &str) -> bool {
    let primary = language
        .split(['-', '_'])
        .next()
        .unwrap_or(language)
        .to_ascii_lowercase();
    matches!(
        primary.as_str(),
        "ar" | "he" | "fa" | "ur" | "ps" | "sd" | "ug" | "yi" | "dv" | "ckb" | "prs"
    )
}

fn wrap_xhtml_document(title: &str, language: &str, body_html: &str) -> String {
    let escaped_title = xml_escape(title);
    let escaped_lang = xml_escape(language);
    let content = if is_rtl_language(language) {
        format!("<div dir=\"rtl\">\n{body_html}\n</div>")
    } else {
        body_html.to_owned()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{escaped_lang}\" lang=\"{escaped_lang}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>{escaped_title}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"chapter\">\n{content}\n  </body>\n</html>\n"
    )
}

fn render_comic_page_xhtml(title: &str, language: &str, image_src: &str) -> String {
    let escaped_title = xml_escape(title);
    let escaped_lang = xml_escape(language);
    let escaped_src = xml_escape(image_src);

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{escaped_lang}\" lang=\"{escaped_lang}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <title>{escaped_title}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"chapter comic-page\">\n    <div class=\"comic-frame\">\n      <img src=\"{escaped_src}\" alt=\"{escaped_title}\" />\n    </div>\n  </body>\n</html>\n"
    )
}

fn matching_image_extension(original_id: &str, media_type: &str, sniffed: &str) -> String {
    let original_extension = original_id
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    let matches = matches!(
        (media_type, original_extension.as_deref()),
        ("image/jpeg", Some("jpg" | "jpeg")) | ("image/png", Some("png"))
    );
    if matches {
        original_extension.unwrap_or_else(|| sniffed.to_owned())
    } else {
        sniffed.to_owned()
    }
}

fn unique_asset_name(
    original_id: &str,
    page_index: usize,
    index_in_page: usize,
    extension: &str,
    used: &mut HashSet<String>,
) -> String {
    let stem = asset_stem_from_id(original_id);
    let base = format!("{stem}.{extension}");
    if used.insert(base.clone()) {
        return base;
    }

    let candidate = format!("{stem}-p{page_index:04}-{index_in_page:02}.{extension}");
    if used.insert(candidate.clone()) {
        return candidate;
    }

    let mut counter = 2_usize;
    loop {
        let candidate = format!("{stem}-p{page_index:04}-{index_in_page:02}-{counter}.{extension}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        counter += 1;
    }
}

fn asset_stem_from_id(input: &str) -> String {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or(input);
    let stem = leaf.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(leaf);
    let mut cleaned = String::new();

    for ch in stem.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            ch
        } else {
            '-'
        };
        if mapped == '-' && (cleaned.is_empty() || cleaned.ends_with('-')) {
            continue;
        }
        cleaned.push(mapped);
    }

    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        return String::from("image");
    }

    cleaned.chars().take(60).collect()
}

fn sanitize_file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| String::from("Document"))
}

pub(crate) fn slugify(value: &str) -> String {
    let mut slug = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();

    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }

    slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        String::from("chapter")
    } else {
        slug
    }
}

fn xml_escape(input: &str) -> String {
    escape_xml_attribute(input)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_image_descriptions, decode_ocr_image_base64, extract_images, is_rtl_language,
        is_simple_page_label, merge_continued_tables_across_pages, normalize_scene_breaks,
        page_break_marker, render_markdown_to_html, replace_image_placeholders,
        replace_table_placeholders, replace_table_reference, resolve_comic_page_image_path,
        split_into_chapters, wrap_xhtml_document,
    };
    use crate::models::{OcrImage, OcrPage, OcrTable, TableFormat};
    use serde_json::json;
    use std::collections::{HashMap, HashSet};

    const TINY_PNG_DATA_URI: &str = "data:image/jpeg;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR4nGP4DwQACfsD/fteaysAAAAASUVORK5CYII=";

    fn page_with_images(index: usize, markdown: &str, images: Vec<OcrImage>) -> OcrPage {
        OcrPage {
            index,
            markdown: markdown.to_string(),
            images,
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: None,
            footer: None,
            dimensions: None,
        }
    }

    #[test]
    fn repeated_image_ids_are_scoped_to_their_page() {
        let pages = vec![
            page_with_images(
                0,
                "![img-0.jpeg](img-0.jpeg)",
                vec![OcrImage {
                    id: "img-0.jpeg".to_string(),
                    image_base64: Some(TINY_PNG_DATA_URI.to_string()),
                    extra: HashMap::new(),
                }],
            ),
            page_with_images(
                1,
                "![img-0.jpeg](img-0.jpeg)",
                vec![OcrImage {
                    id: "img-0.jpeg".to_string(),
                    image_base64: Some(TINY_PNG_DATA_URI.to_string()),
                    extra: HashMap::new(),
                }],
            ),
        ];

        let extracted = extract_images(&pages, true).expect("images should be extracted");
        assert_eq!(extracted.images.len(), 2);
        assert!(extracted.warnings.is_empty());
        assert_eq!(extracted.images[0].media_type, "image/png");
        assert_eq!(extracted.images[1].media_type, "image/png");
        assert_ne!(extracted.images[0].file_name, extracted.images[1].file_name);

        let first =
            replace_image_placeholders(pages[0].markdown.clone(), extracted.page_maps.get(&0));
        let second =
            replace_image_placeholders(pages[1].markdown.clone(), extracted.page_maps.get(&1));
        assert!(first.contains("../images/img-0.png"));
        assert!(second.contains("../images/img-0-p0001-00.png"));
        assert_ne!(first, second);
    }

    #[test]
    fn invalid_and_unsupported_images_are_skipped_and_unresolved_references_removed() {
        let svg_data_uri =
            "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciLz4=";
        let page = page_with_images(
            2,
            "![bad](img-bad.jpeg)\n\n![svg](img-svg.jpeg)\n\n![missing](img-missing.jpeg)\n\n![gone](img-99.jpeg)\n\n![good](img-good.jpeg)",
            vec![
                OcrImage {
                    id: "img-bad.jpeg".to_string(),
                    image_base64: Some("@@@not base64@@@".to_string()),
                    extra: HashMap::new(),
                },
                OcrImage {
                    id: "img-svg.jpeg".to_string(),
                    image_base64: Some(svg_data_uri.to_string()),
                    extra: HashMap::new(),
                },
                OcrImage {
                    id: "img-missing.jpeg".to_string(),
                    image_base64: None,
                    extra: HashMap::new(),
                },
                OcrImage {
                    id: "img-good.jpeg".to_string(),
                    image_base64: Some(TINY_PNG_DATA_URI.to_string()),
                    extra: HashMap::new(),
                },
            ],
        );

        let extracted = extract_images(std::slice::from_ref(&page), true)
            .expect("bad images must not abort extraction");
        assert_eq!(extracted.images.len(), 1);
        assert_eq!(extracted.images[0].file_name, "img-good.png");
        assert_eq!(extracted.cover_image.as_deref(), Some("img-good.png"));
        assert_eq!(
            extracted.warnings,
            vec![
                "Skipped 3 OCR pictures on page 3: missing, invalid, or unsupported image data."
                    .to_string()
            ]
        );

        let markdown =
            replace_image_placeholders(page.markdown.clone(), extracted.page_maps.get(&page.index));
        assert!(markdown.contains("![good](../images/img-good.png)"));
        assert!(!markdown.contains("img-bad"));
        assert!(!markdown.contains("img-svg"));
        assert!(!markdown.contains("img-missing"));
        assert!(!markdown.contains("img-99"));
    }

    #[test]
    fn skipped_image_warning_lists_count_and_all_affected_pages() {
        let bad_page_one = page_with_images(
            0,
            "# One",
            vec![OcrImage {
                id: "img-bad.jpeg".to_string(),
                image_base64: Some("@@@not base64@@@".to_string()),
                extra: HashMap::new(),
            }],
        );
        let good_page = page_with_images(1, "# Two", Vec::new());
        let bad_page_three = page_with_images(
            2,
            "# Three",
            vec![
                OcrImage {
                    id: "img-missing.jpeg".to_string(),
                    image_base64: None,
                    extra: HashMap::new(),
                },
                OcrImage {
                    id: "img-other.jpeg".to_string(),
                    image_base64: Some("data:image/svg+xml;base64,PHN2Zy8+".to_string()),
                    extra: HashMap::new(),
                },
            ],
        );

        let extracted = extract_images(&[bad_page_one, good_page, bad_page_three], true)
            .expect("bad images must not abort extraction");
        assert_eq!(
            extracted.warnings,
            vec![
                "Skipped 3 OCR pictures on pages 1, 3: missing, invalid, or unsupported image data."
                    .to_string()
            ]
        );
    }

    #[test]
    fn image_ids_cannot_choose_asset_paths() {
        let page = page_with_images(
            0,
            "![x](../../../../evil.xhtml)",
            vec![OcrImage {
                id: "../../../../evil.xhtml".to_string(),
                image_base64: Some(TINY_PNG_DATA_URI.to_string()),
                extra: HashMap::new(),
            }],
        );

        let extracted = extract_images(&[page], true).expect("image should be extracted");
        assert_eq!(extracted.images.len(), 1);
        assert_eq!(extracted.images[0].file_name, "evil.png");
        assert_eq!(
            extracted.page_maps[&0]["../../../../evil.xhtml"],
            "../images/evil.png"
        );
    }

    #[test]
    fn three_star_scene_break_becomes_a_thematic_break() {
        let normalized = normalize_scene_breaks("Before\n\n*\n\n*\n\n*\n\nAfter".to_string());
        assert!(normalized.contains("\n---\n"));
        assert!(!normalized.contains("*\n\n*"));
        let rendered = render_markdown_to_html(&normalized, &HashSet::new());
        assert!(rendered.contains("<hr />"));
        assert!(!rendered.contains("<li></li>"));
        assert_eq!(
            normalize_scene_breaks("Before\n\n*\n\nAfter".to_string()),
            "Before\n\n*\n\nAfter"
        );
    }

    #[test]
    fn image_captions_become_label_alt_text_and_uncaptioned_filenames_become_empty() {
        let markdown = concat!(
            "![img-0.jpeg](../images/img-0.jpeg)\n\n",
            "Figure 1: Vibration of three fences over one day.\n\n",
            "![img-1.jpeg](../images/img-1.jpeg)\n\n",
            "A verse line without a caption.\n\n",
            "![img-2.jpeg](../images/img-2.jpeg)\n\n",
            "Abbildung 2 Die Brücke über den Fluss."
        );
        let described = apply_image_descriptions(markdown.to_string());
        assert!(described.contains("![Figure 1](../images/img-0.jpeg)"));
        assert!(described.contains("![](../images/img-1.jpeg)"));
        assert!(described.contains("![Abbildung 2](../images/img-2.jpeg)"));
        assert!(!described.contains("![img-0.jpeg]"));
        assert!(!described.contains("![Figure 1:"));
    }

    #[test]
    fn ordinary_sentences_after_pictures_are_not_captions() {
        let markdown = concat!(
            "![img-0.jpeg](../images/img-0.jpeg)\n\n",
            "Mapping the town took two years.\n\n",
            "![img-1.jpeg](../images/img-1.jpeg)\n\n",
            "Figures are given in the appendix.\n\n",
            "![img-2.jpeg](../images/img-2.jpeg)\n\n",
            "Figure shows the result."
        );
        let described = apply_image_descriptions(markdown.to_string());
        assert!(described.contains("![](../images/img-0.jpeg)"));
        assert!(described.contains("![](../images/img-1.jpeg)"));
        assert!(described.contains("![](../images/img-2.jpeg)"));
        assert!(!described.contains("![Map"));
        assert!(!described.contains("![Figure"));
    }

    #[test]
    fn caption_labels_accept_numbers_and_punctuation() {
        let markdown = concat!(
            "![img-0.jpeg](../images/img-0.jpeg)\n\n",
            "Map: The county in 1850.\n\n",
            "![img-1.jpeg](../images/img-1.jpeg)\n\n",
            "Abb. 3: Die Brücke am Fluss.\n\n",
            "![img-2.jpeg](../images/img-2.jpeg)\n\n",
            "Tafel IV. Der alte Turm.\n\n",
            "![img-3.jpeg](../images/img-3.jpeg)\n\n",
            "Figure 3.4: A detail.\n\n",
            "![img-4.jpeg](../images/img-4.jpeg)\n\n",
            "Figure 2a — Another detail.\n\n",
            "![img-5.jpeg](../images/img-5.jpeg)\n\n",
            "Plate A1: Final plate.\n\n",
            "![img-6.jpeg](../images/img-6.jpeg)\n\n",
            "Figure 12: Twelve.\n\n",
            "![img-7.jpeg](../images/img-7.jpeg)\n\n",
            "Map. Another county map."
        );
        let described = apply_image_descriptions(markdown.to_string());
        assert!(described.contains("![Map](../images/img-0.jpeg)"));
        assert!(described.contains("![Abb. 3](../images/img-1.jpeg)"));
        assert!(described.contains("![Tafel IV](../images/img-2.jpeg)"));
        assert!(described.contains("![Figure 3.4](../images/img-3.jpeg)"));
        assert!(described.contains("![Figure 2a](../images/img-4.jpeg)"));
        assert!(described.contains("![Plate A1](../images/img-5.jpeg)"));
        assert!(described.contains("![Figure 12](../images/img-6.jpeg)"));
        assert!(described.contains("![Map](../images/img-7.jpeg)"));
    }

    #[test]
    fn descriptive_alt_text_is_not_replaced_when_no_caption_exists() {
        let markdown = "![A map of the town](../images/map.jpeg)";
        let described = apply_image_descriptions(markdown.to_string());
        assert_eq!(described, markdown);

        let rendered = render_markdown_to_html(
            &described,
            &HashSet::from(["../images/map.jpeg".to_string()]),
        );
        assert!(rendered.contains("alt=\"A map of the town\""));
    }

    #[test]
    fn captioned_image_alt_is_rendered_in_html() {
        let markdown = concat!(
            "![img-0.jpeg](../images/img-0.jpeg)\n\n",
            "Figure 2: Error over speed."
        );
        let described = apply_image_descriptions(markdown.to_string());
        let rendered = render_markdown_to_html(
            &described,
            &HashSet::from(["../images/img-0.jpeg".to_string()]),
        );
        assert!(rendered.contains("alt=\"Figure 2\""));
    }

    #[test]
    fn rtl_languages_set_direction_and_lang_attributes() {
        assert!(is_rtl_language("ar"));
        assert!(is_rtl_language("ar-EG"));
        assert!(is_rtl_language("he"));
        assert!(!is_rtl_language("ja"));
        assert!(!is_rtl_language("en"));

        let arabic = wrap_xhtml_document("Title", "ar", "<p>text</p>");
        assert!(arabic.contains("xml:lang=\"ar\" lang=\"ar\""));
        assert!(arabic.contains("<body class=\"chapter\">\n<div dir=\"rtl\">"));
        let english = wrap_xhtml_document("Title", "en", "<p>text</p>");
        assert!(english.contains("xml:lang=\"en\" lang=\"en\""));
        assert!(!english.contains("dir=\"rtl\""));
    }

    #[test]
    fn page_break_marker_moves_to_the_chapter_it_precedes() {
        let markdown = format!(
            "Intro\n\n{}\n\n# Chapter Two\n\nBody text.",
            page_break_marker(2, "2")
        );
        let chapters = split_into_chapters(&markdown);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].0, "Introduction");
        assert_eq!(chapters[0].1, "Intro");
        assert_eq!(chapters[1].0, "Chapter Two");
        assert!(chapters[1].1.starts_with(
            "<span epub:type=\"pagebreak\" role=\"doc-pagebreak\" id=\"page-002\" aria-label=\"2\"></span>"
        ));
        assert!(chapters[1].1.contains("Body text."));
    }

    #[test]
    fn simple_page_labels_accept_numbers_and_roman_numerals() {
        assert!(is_simple_page_label("12"));
        assert!(is_simple_page_label("iv"));
        assert!(!is_simple_page_label("Seite 2 von 5"));
        assert!(!is_simple_page_label(""));
    }

    #[test]
    fn continued_table_appends_following_rows() {
        let first =
            "<table><tr><th>Nr.</th><th>Zweck</th></tr><tr><td>1</td><td>A</td></tr></table>";
        let second = "<table><tr><th>Nr.</th><th>Zweck</th></tr><tr><td>2</td><td>B</td></tr><tr><td><b>Summe</b></td><td>3</td></tr></table>";
        let merged = merge_continued_tables_across_pages(vec![
            format!("Page one\n\n{first}"),
            format!("{second}\n\nAfter table"),
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].matches("<table").count(), 1);
        assert_eq!(merged[0].matches("<th>Nr.</th>").count(), 1);
        assert!(merged[0].contains("<tr><td>1</td><td>A</td></tr>"));
        assert!(merged[0]
            .contains("<tr><td>2</td><td>B</td></tr><tr><td><b>Summe</b></td><td>3</td></tr>"));
        assert_eq!(merged[1], "\n\nAfter table");
    }

    #[test]
    fn identical_data_rows_are_not_removed() {
        let first = "<table><tr><th>Day</th><th>Item</th><th>Amount</th></tr><tr><td>Mon</td><td>Tea</td><td>2.80</td></tr><tr><td>Tue</td><td>Coffee</td><td>3.50</td></tr></table>";
        let second = "<table><tr><th>Day</th><th>Item</th><th>Amount</th></tr><tr><td>Tue</td><td>Coffee</td><td>3.50</td></tr><tr><td>Wed</td><td>Coffee</td><td>3.50</td></tr></table>";
        let merged = merge_continued_tables_across_pages(vec![
            format!("# Expenses\n\n{first}"),
            format!("{second}\n\nTwo coffees on Tuesday."),
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].matches("<table").count(), 1);
        assert_eq!(merged[0].matches("<th>Day</th>").count(), 1);
        assert_eq!(
            merged[0]
                .matches("<tr><td>Tue</td><td>Coffee</td><td>3.50</td></tr>")
                .count(),
            2
        );
        assert_eq!(merged[0].matches("<tr><td>Mon</td>").count(), 1);
        assert_eq!(merged[0].matches("<tr><td>Wed</td>").count(), 1);
        assert!(merged[1].contains("Two coffees on Tuesday."));
    }

    #[test]
    fn equal_tables_on_one_page_stay_separate() {
        let empty =
            "<table><tr><th>Name</th><th>Points</th></tr><tr><td></td><td></td></tr></table>";
        let page = format!("## Two forms on one page\n\n{empty}\n\n{empty}\n\nEnd.");
        let merged = merge_continued_tables_across_pages(vec![page.clone()]);
        assert_eq!(merged, vec![page]);
        assert_eq!(merged[0].matches("<table").count(), 2);
    }

    #[test]
    fn only_last_table_and_next_first_table_join() {
        let table = "<table><tr><th>A</th></tr><tr><td>1</td></tr></table>";
        let continuation = "<table><tr><th>A</th></tr><tr><td>2</td></tr></table>";
        let before_text = merge_continued_tables_across_pages(vec![
            format!("{table}\n\nText after table"),
            continuation.to_owned(),
        ]);
        assert_eq!(
            before_text
                .iter()
                .map(|p| p.matches("<table").count())
                .sum::<usize>(),
            2
        );

        let after_text = merge_continued_tables_across_pages(vec![
            table.to_owned(),
            format!("Heading\n\n{continuation}"),
        ]);
        assert_eq!(
            after_text
                .iter()
                .map(|p| p.matches("<table").count())
                .sum::<usize>(),
            2
        );
    }

    #[test]
    fn multi_row_th_headers_are_dropped_from_the_second_table() {
        let first_header = "<tr><th rowspan=\"2\">Town</th><th colspan=\"2\">Vehicles</th></tr><tr><th>by hand</th><th>by fence</th></tr>";
        let first = format!(
            "<table>{first_header}<tr><td>Pity Me</td><td>870</td><td>866</td></tr></table>"
        );
        let second =
            format!("<table>{first_header}<tr><td>Ugley</td><td>120</td><td>119</td></tr></table>");
        let merged =
            merge_continued_tables_across_pages(vec![first, format!("{second}\n\nThe end.")]);
        assert_eq!(merged[0].matches("<table").count(), 1);
        assert_eq!(merged[0].matches("<th rowspan=\"2\">Town</th>").count(), 1);
        assert_eq!(merged[0].matches("<th>by hand</th>").count(), 1);
        assert_eq!(
            merged[0].matches("<th colspan=\"2\">Vehicles</th>").count(),
            1
        );
        assert!(merged[0].contains("<td>Pity Me</td><td>870</td><td>866</td></tr><tr><td>Ugley</td><td>120</td><td>119</td></tr></table>"));
        assert!(merged[1].contains("The end."));
    }

    #[test]
    fn tables_without_th_join_only_when_first_rows_match() {
        let first =
            "<table><tr><td>Day</td><td>Item</td></tr><tr><td>Mon</td><td>Tea</td></tr></table>";
        let matching =
            "<table><tr><td>Day</td><td>Item</td></tr><tr><td>Tue</td><td>Coffee</td></tr></table>";
        let merged =
            merge_continued_tables_across_pages(vec![first.to_owned(), matching.to_owned()]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].matches("<table").count(), 1);
        assert_eq!(merged[0].matches("<td>Day</td>").count(), 1);
        assert!(
            merged[0].contains("<td>Mon</td><td>Tea</td></tr><tr><td>Tue</td><td>Coffee</td></tr>")
        );

        let different =
            "<table><tr><td>Day</td><td>Amount</td></tr><tr><td>Tue</td><td>3.50</td></tr></table>";
        let kept =
            merge_continued_tables_across_pages(vec![first.to_owned(), different.to_owned()]);
        assert_eq!(
            kept.iter()
                .map(|p| p.matches("<table").count())
                .sum::<usize>(),
            2
        );
    }

    #[test]
    fn continued_table_keeps_page_markers() {
        let first = "<table><tr><th>Nr.</th></tr><tr><td>1</td></tr></table>";
        let second = "<table><tr><th>Nr.</th></tr><tr><td>2</td></tr></table>";
        let marker = "<span epub:type=\"pagebreak\" role=\"doc-pagebreak\" id=\"page-002\" aria-label=\"2\"></span>";
        let merged = merge_continued_tables_across_pages(vec![
            first.to_owned(),
            format!("{marker}\n\n{second}\n\nText"),
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].matches("<table").count(), 1);
        assert!(merged[0].contains("<td>1</td></tr><tr><td>2</td></tr>"));
        assert_eq!(merged[1].matches(marker).count(), 1);
        assert!(merged[1].contains("Text"));

        let only_table = merge_continued_tables_across_pages(vec![
            first.to_owned(),
            format!("{marker}\n\n{second}"),
            "<table><tr><th>Nr.</th></tr><tr><td>3</td></tr></table>".to_owned(),
        ]);
        assert_eq!(only_table.len(), 1);
        assert_eq!(only_table[0].matches(marker).count(), 1);
        assert!(only_table[0].contains("<td>1</td></tr><tr><td>2</td></tr><tr><td>3</td></tr>"));
    }

    #[test]
    fn split_uses_h1_boundaries() {
        let markdown = "# One\nA\n\n# Two\nB";
        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].0, "One");
        assert_eq!(chapters[1].0, "Two");
    }

    #[test]
    fn split_uses_h2_boundaries_when_no_h1_exists() {
        let markdown = "## First\nA\n\n## Second\nB";
        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].0, "First");
        assert_eq!(chapters[1].0, "Second");
    }

    #[test]
    fn split_detects_setext_h1_boundaries() {
        let markdown = "One\n===\nBody A\n\nTwo\n===\nBody B";
        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].0, "One");
        assert_eq!(chapters[1].0, "Two");
    }

    #[test]
    fn split_detects_chapter_style_lines() {
        let markdown = "CHAPTER 1\nBody A\n\nCHAPTER 2\nBody B";
        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].0, "CHAPTER 1");
        assert_eq!(chapters[1].0, "CHAPTER 2");
    }

    #[test]
    fn split_uses_repeated_h2_when_single_h1_is_the_book_title() {
        let markdown = "preprint line\n\n# Quiet Lanes\n\nby M. Oduya\n\n## Abstract\nAbstract body.\n\n## 1 Introduction\nIntro body.\n\n## 2 Method\nMethod body.";

        let chapters = split_into_chapters(markdown);
        let titles = chapters
            .iter()
            .map(|(title, _)| title.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            titles,
            vec!["Quiet Lanes", "Abstract", "1 Introduction", "2 Method"]
        );
        assert!(chapters[0].1.contains("preprint line"));
        assert!(chapters[0].1.contains("# Quiet Lanes"));
        assert!(!chapters[0].1.contains("Abstract body."));
    }

    #[test]
    fn split_preserves_short_explicit_final_chapter() {
        let markdown = "# One\nBody one.\n\n# Two\nBody two.\n\n# Three\nThe end.";

        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[2].0, "Three");
        assert!(chapters[2].1.contains("The end."));
        assert!(!chapters[1].1.contains("The end."));
    }

    #[test]
    fn split_merges_adjacent_title_headings_into_one_title_page() {
        let markdown = "# ALICE'S ADVENTURES\n\n# IN WONDERLAND\n\nBY LEWIS CARROLL";

        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].0, "ALICE'S ADVENTURES IN WONDERLAND");
        assert!(chapters[0]
            .1
            .starts_with("# ALICE'S ADVENTURES IN WONDERLAND"));
        assert!(!chapters[0].1.contains("# IN WONDERLAND"));
        assert!(chapters[0].1.contains("BY LEWIS CARROLL"));
    }

    #[test]
    fn split_combines_chapter_number_and_name() {
        let markdown =
            "# CHAPTER I\n\n## DOWN THE RABBIT-HOLE\n\nALICE was beginning to get very tired.";

        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].0, "CHAPTER I: DOWN THE RABBIT-HOLE");
        assert!(chapters[0]
            .1
            .starts_with("# CHAPTER I: DOWN THE RABBIT-HOLE"));
        assert!(!chapters[0].1.contains("## DOWN THE RABBIT-HOLE"));
        assert!(chapters[0].1.contains("ALICE was beginning"));
    }

    #[test]
    fn split_uses_colon_between_adjacent_part_and_chapter_headings() {
        let markdown = "# PART ONE\n\n# CHAPTER I\n\nBody text.";

        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].0, "PART ONE: CHAPTER I");
        assert!(chapters[0].1.starts_with("# PART ONE: CHAPTER I"));
        assert!(chapters[0].1.contains("Body text."));
    }

    #[test]
    fn split_keeps_recipe_subheading_separate_from_section_heading() {
        let markdown = "# BREAD\n\n## Golden Corn Cake\n\n- flour\n- milk";

        let chapters = split_into_chapters(markdown);
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].0, "BREAD");
        assert!(chapters[0].1.contains("# BREAD"));
        assert!(chapters[0].1.contains("## Golden Corn Cake"));
    }

    #[test]
    fn table_replacement_handles_multiple_placeholder_shapes() {
        let page = OcrPage {
            index: 0,
            markdown: String::new(),
            images: Vec::new(),
            tables: vec![OcrTable {
                id: Some("table-main.html".to_string()),
                html: Some("<table><tr><td>X</td></tr></table>".to_string()),
                markdown: None,
                content: None,
                extra: [("table_id".to_string(), json!("table-main.html"))]
                    .into_iter()
                    .collect(),
            }],
            hyperlinks: Vec::new(),
            header: None,
            footer: None,
            dimensions: None,
        };

        let markdown = [
            "[table-main.html](table-main.html)",
            "[Table](./table-main.html \"Main table\")",
            "<table-main.html>",
            "table-main.html",
        ]
        .join("\n\n");

        let replaced = replace_table_placeholders(markdown, &page, TableFormat::Html);
        assert!(replaced.contains("<table><tr><td>X</td></tr></table>"));
        assert!(!replaced.contains("table-main.html)"));
        assert!(!replaced.contains("<table-main.html>"));
    }

    #[test]
    fn table_replacement_keeps_dollar_signs() {
        let table =
            "<table><tr><td>$12.99</td><td>$0</td><td>$total and ${total}</td></tr></table>";
        for reference in [
            "[Prices](prices.html)",
            "<prices.html>",
            "[prices.html]",
            "prices.html",
        ] {
            let replaced = replace_table_reference(reference.to_string(), "prices.html", table);
            assert_eq!(replaced.trim(), table, "for {reference}");
        }
    }

    #[test]
    fn image_decoder_accepts_data_uri_base64_payload() {
        let decoded = decode_ocr_image_base64("data:image/jpeg;base64,dGVzdA==")
            .expect("data uri payload should decode");
        assert_eq!(decoded, b"test");
    }

    #[test]
    fn image_decoder_ignores_embedded_whitespace() {
        let decoded = decode_ocr_image_base64("data:image/png;base64,dG Vz\ndA==")
            .expect("payload with whitespace should decode");
        assert_eq!(decoded, b"test");
    }

    #[test]
    fn raw_table_html_is_made_xhtml_compatible() {
        // Raw HTML blocks (e.g. OCR table payloads) pass straight through the markdown
        // renderer, so void elements and bare ampersands must be normalized for XHTML.
        let rendered = render_markdown_to_html(
            "<table><tr><td>AT&T<br></td><td><img src=\"a.png\"></td></tr></table>",
            &HashSet::new(),
        );

        assert!(rendered.contains("AT&amp;T"));
        assert!(rendered.contains("<br />"));
        assert!(!rendered.contains("<img"));
        assert!(!rendered.contains("<br>"));
    }

    #[test]
    fn renders_verse_line_breaks_and_keeps_dates_as_text() {
        let verse = render_markdown_to_html(
            "How doth the little crocodile\nImprove his shining tail,",
            &HashSet::new(),
        );
        assert!(verse.contains("crocodile<br />"));
        assert!(verse.contains("Improve his shining tail,"));

        let letter = render_markdown_to_html(
            "Anna Muster\nBeispielweg 3\n\n12. März 1987",
            &HashSet::new(),
        );
        assert!(letter.contains("Anna Muster<br />"));
        assert!(letter.contains("Beispielweg 3"));
        assert!(letter.contains("12. März 1987"));
        assert!(!letter.contains("<ol"));
    }

    #[test]
    fn renders_scripts_and_formulas_without_raw_tex() {
        let rendered = render_markdown_to_html(
            "The area is 20 m$^{2}$ and $f_0 = \\frac{c}{2L}$ with $v < 60$.",
            &HashSet::new(),
        );
        assert!(rendered.contains("m<sup>2</sup>"));
        assert!(rendered.contains("<math "));
        assert!(rendered.contains("<mfrac>"));
        assert!(!rendered.contains("$"));
        assert!(!rendered.contains("<mi>frac</mi>"));
    }

    #[test]
    fn renders_currency_as_text_and_formulas_after_it_as_math() {
        let rendered = render_markdown_to_html(
            "Between $4,000 and $6,000 were spent. An area of 20 m$^{2}$ and H$_{2}$O.",
            &HashSet::new(),
        );
        assert!(rendered.contains("Between $4,000 and $6,000 were spent."));
        assert!(rendered.contains("20 m<sup>2</sup>"));
        assert!(rendered.contains("H<sub>2</sub>O"));
        assert!(!rendered.contains("<math"));
    }

    #[test]
    fn comic_image_resolution_prefers_page_image_ids() {
        let page = OcrPage {
            index: 0,
            markdown: String::from("![Page](img-1.png)"),
            images: vec![crate::models::OcrImage {
                id: String::from("img-1.png"),
                image_base64: Some(String::from("AAA=")),
                extra: HashMap::new(),
            }],
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: None,
            footer: None,
            dimensions: None,
        };

        let map = HashMap::from([(
            String::from("img-1.png"),
            String::from("../images/img-1.png"),
        )]);
        let resolved = resolve_comic_page_image_path(
            &page,
            &map,
            &HashMap::from([(String::from("img-1.png"), 100)]),
        );
        assert_eq!(resolved.as_deref(), Some("../images/img-1.png"));
    }

    #[test]
    fn comic_image_resolution_chooses_largest_image() {
        let page = OcrPage {
            index: 0,
            markdown: String::from("![small](small.png)\n![large](large.png)"),
            images: vec![
                crate::models::OcrImage {
                    id: String::from("small.png"),
                    image_base64: Some(String::from("AAA=")),
                    extra: HashMap::new(),
                },
                crate::models::OcrImage {
                    id: String::from("large.png"),
                    image_base64: Some(String::from("AAA=")),
                    extra: HashMap::new(),
                },
            ],
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: None,
            footer: None,
            dimensions: None,
        };
        let map = HashMap::from([
            (
                String::from("small.png"),
                String::from("../images/small.png"),
            ),
            (
                String::from("large.png"),
                String::from("../images/large.png"),
            ),
        ]);
        let areas = HashMap::from([
            (String::from("small.png"), 1_000),
            (String::from("large.png"), 90_000),
        ]);
        let resolved = resolve_comic_page_image_path(&page, &map, &areas);
        assert_eq!(resolved.as_deref(), Some("../images/large.png"));
    }

    #[test]
    fn comic_markdown_cannot_supply_a_missing_page_image() {
        let page = OcrPage {
            index: 1,
            markdown: String::from("![Page](../images/page-002.jpg)"),
            images: Vec::new(),
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: None,
            footer: None,
            dimensions: None,
        };

        let map = HashMap::from([(
            String::from("other.jpg"),
            String::from("../images/other.jpg"),
        )]);
        let areas = HashMap::new();
        assert_eq!(resolve_comic_page_image_path(&page, &map, &areas), None);

        let mut page = page;
        page.markdown = "![Earlier page](other.jpg)".into();
        assert_eq!(resolve_comic_page_image_path(&page, &map, &areas), None);

        page.images.push(crate::models::OcrImage {
            id: "other.jpg".into(),
            image_base64: None,
            extra: HashMap::new(),
        });
        assert_eq!(resolve_comic_page_image_path(&page, &map, &areas), None);
    }
    #[test]
    fn raw_table_html_and_named_entities_are_rendered_as_xhtml() {
        let rendered = render_markdown_to_html(
            "<table><tr><td>AT&T &minus;1&nbsp;%<br></td></tr></table>",
            &HashSet::new(),
        );

        assert!(rendered.contains("AT&amp;T"));
        assert!(rendered.contains('−'));
        assert!(rendered.contains('\u{a0}'));
        assert!(rendered.contains("<br />"));
        assert!(!rendered.contains("<br>"));
        assert!(!rendered.contains("&minus;"));
    }

    #[test]
    fn unknown_angle_bracket_tags_stay_as_text_but_known_html_is_processed() {
        let rendered = render_markdown_to_html(
            "Dear <Name>, please run the program with <file> and wait. A List<String> holds text. 3 < 4 and x <y> z.",
            &HashSet::new(),
        );
        assert!(rendered
            .contains("Dear &lt;Name&gt;, please run the program with &lt;file&gt; and wait."));
        assert!(rendered.contains("List&lt;String&gt;"));
        assert!(rendered.contains("3 &lt; 4"));
        assert!(rendered.contains("x &lt;y&gt; z"));

        let known = render_markdown_to_html(
            "<center>In the middle</center> <script>alert(1)</script>",
            &HashSet::new(),
        );
        assert!(known.contains("In the middle"));
        assert!(!known.contains("&lt;center&gt;"));
        assert!(!known.contains("alert"));
    }

    #[test]
    fn inline_mathml_tags_reach_the_sanitizer() {
        let rendered = render_markdown_to_html(
            r#"Before <math><msup><mi onclick="ignore()">x</mi><mn>2</mn></msup></math> after <mi>."#,
            &HashSet::new(),
        );
        assert!(
            rendered.contains("<msup><mi>x</mi><mn>2</mn></msup></math>"),
            "{rendered}"
        );
        assert!(rendered.contains("after &lt;mi&gt;."), "{rendered}");
        assert!(!rendered.contains("onclick"));
    }

    #[test]
    fn markdown_table_column_alignment_is_rendered() {
        let rendered = render_markdown_to_html(
            "| Item | Price | Note |\n|:---|---:|:---:|\n| Tea | 3.50 | hot |",
            &HashSet::new(),
        );
        assert!(rendered.contains("style=\"text-align: left\""));
        assert!(rendered.contains("style=\"text-align: right\""));
        assert!(rendered.contains("style=\"text-align: center\""));
    }

    #[test]
    fn existing_character_references_are_preserved_as_characters() {
        let rendered = render_markdown_to_html(
            "<p>a &amp; b &#160; c &#x41; <br /> <img src=\"x.png\" /></p>",
            &HashSet::new(),
        );

        assert!(
            rendered.contains("a &amp; b \u{a0} c A"),
            "rendered: {rendered}"
        );
        assert!(!rendered.contains("&amp;amp;"));
        assert_eq!(rendered.matches("<br />").count(), 1);
        assert!(!rendered.contains("<img"));
    }

    #[test]
    fn jpeg_image_keeps_matching_original_extension() {
        let valid_jpeg = "/9j/4AAQSkZJRgABAQAASABIAAD/4QBMRXhpZgAATU0AKgAAAAgAAYdpAAQAAAABAAAAGgAAAAAAA6ABAAMAAAABAAEAAKACAAQAAAABAAAAAaADAAQAAAABAAAAAQAAAAD/7QA4UGhvdG9zaG9wIDMuMAA4QklNBAQAAAAAAAA4QklNBCUAAAAAABDUHYzZjwCyBOmACZjs+EJ+/8AAEQgAAQABAwEiAAIRAQMRAf/EAB8AAAEFAQEBAQEBAAAAAAAAAAABAgMEBQYHCAkKC//EALUQAAIBAwMCBAMFBQQEAAABfQECAwAEEQUSITFBBhNRYQcicRQygZGhCCNCscEVUtHwJDNicoIJChYXGBkaJSYnKCkqNDU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6g4SFhoeIiYqSk5SVlpeYmZqio6Slpqeoqaqys7S1tre4ubrCw8TFxsfIycrS09TV1tfY2drh4uPk5ebn6Onq8fLz9PX29/j5+v/EAB8BAAMBAQEBAQEBAQEAAAAAAAABAgMEBQYHCAkKC//EALURAAIBAgQEAwQHBQQEAAECdwABAgMRBAUhMQYSQVEHYXETIjKBCBRCkaGxwQkjM1LwFWJy0QoWJDThJfEXGBkaJicoKSo1Njc4OTpDREVGR0hJSlNUVVZXWFlaY2RlZmdoaWpzdHV2d3h5eoKDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uLj5OXm5+jp6vLz9PX29/j5+v/bAEMAAgICAgICAwICAwUDAwMFBgUFBQUGCAYGBgYGCAoICAgICAgKCgoKCgoKCgwMDAwMDA4ODg4ODw8PDw8PDw8PD//bAEMBAgICBAQEBwQEBxALCQsQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEP/dAAQAAf/aAAwDAQACEQMRAD8A/fyiiigD/9k=";
        let pages = vec![OcrPage {
            index: 0,
            markdown: String::new(),
            images: vec![crate::models::OcrImage {
                id: String::from("img-0.jpeg"),
                image_base64: Some(valid_jpeg.to_string()),
                extra: HashMap::new(),
            }],
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: None,
            footer: None,
            dimensions: None,
        }];

        let extracted = extract_images(&pages, true).expect("valid JPEG should be kept");
        assert_eq!(extracted.images.len(), 1);
        assert_eq!(extracted.images[0].media_type, "image/jpeg");
        assert_eq!(extracted.images[0].file_name, "img-0.jpeg");
    }
}
