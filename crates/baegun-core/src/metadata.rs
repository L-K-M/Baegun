use crate::cache;
use crate::mistral;
use crate::models::{BookMetadata, ConvertConfig, MistralOcrResponse};
use regex::Regex;
use std::collections::HashSet;

pub fn resolve_book_metadata(
    cfg: &ConvertConfig,
    pdf_bytes: &[u8],
    ocr_payload: &MistralOcrResponse,
    cache_key: &str,
    warnings: &mut Vec<String>,
) -> BookMetadata {
    let pdf_metadata = extract_pdf_metadata(pdf_bytes);
    let cover_metadata = infer_ocr_cover_metadata(ocr_payload);
    let needs_llm = missing_metadata(cfg, &pdf_metadata, &cover_metadata);
    let llm_metadata = if needs_llm {
        resolve_llm_metadata(cfg, ocr_payload, cache_key, warnings)
    } else {
        None
    };

    merge_metadata(
        cfg,
        pdf_metadata,
        cover_metadata,
        llm_metadata.unwrap_or_default(),
    )
}

/// Returns LLM-generated metadata, reusing a cached result when available so that
/// repeat conversions (including OCR cache hits) do not re-issue the chat request.
fn resolve_llm_metadata(
    cfg: &ConvertConfig,
    ocr_payload: &MistralOcrResponse,
    cache_key: &str,
    warnings: &mut Vec<String>,
) -> Option<BookMetadata> {
    if let Some(cached) = cache::load_cached_metadata(cfg, cache_key) {
        return Some(cached);
    }

    let generated = mistral::generate_book_metadata(cfg, ocr_payload).ok()?;
    match cache::store_cached_metadata(cfg, cache_key, &generated) {
        Ok(outcome) => {
            if let Some(warning) = cache::eviction_warning(&outcome.evicted) {
                warnings.push(warning);
            }
        }
        Err(error) => warnings.push(format!(
            "The generated metadata could not be cached ({}).",
            error.message
        )),
    }
    Some(generated)
}

fn missing_metadata(
    cfg: &ConvertConfig,
    pdf_metadata: &BookMetadata,
    cover_metadata: &BookMetadata,
) -> bool {
    let title_missing = missing_opt(cfg.title.as_deref())
        && pdf_metadata.title.is_none()
        && cover_metadata.title.is_none();
    let author_missing = missing_opt(cfg.author.as_deref())
        && pdf_metadata.author.is_none()
        && cover_metadata.author.is_none();
    let publisher_missing =
        missing_opt(cfg.publisher.as_deref()) && pdf_metadata.publisher.is_none();
    let language_missing =
        cfg.language.trim().eq_ignore_ascii_case("en") && pdf_metadata.language.is_none();
    let description_missing = pdf_metadata.description.is_none();
    let subjects_missing = pdf_metadata.subjects.is_empty();

    title_missing
        || author_missing
        || publisher_missing
        || language_missing
        || description_missing
        || subjects_missing
}

fn merge_metadata(
    cfg: &ConvertConfig,
    pdf_metadata: BookMetadata,
    cover_metadata: BookMetadata,
    llm_metadata: BookMetadata,
) -> BookMetadata {
    let mut subjects = Vec::new();
    push_subjects(&mut subjects, pdf_metadata.subjects);
    push_subjects(&mut subjects, llm_metadata.subjects);

    BookMetadata {
        title: first_non_empty([
            cfg.title.clone(),
            cover_metadata.title,
            pdf_metadata.title,
            llm_metadata.title,
        ]),
        author: first_non_empty([
            cfg.author.clone(),
            cover_metadata.author,
            pdf_metadata.author,
            llm_metadata.author,
        ]),
        language: resolve_language(cfg, pdf_metadata.language, llm_metadata.language),
        publisher: first_non_empty([
            cfg.publisher.clone(),
            pdf_metadata.publisher,
            llm_metadata.publisher,
        ]),
        description: first_non_empty([pdf_metadata.description, llm_metadata.description]),
        subjects,
    }
}

fn resolve_language(
    cfg: &ConvertConfig,
    pdf_language: Option<String>,
    llm_language: Option<String>,
) -> Option<String> {
    let configured = clean_metadata_value(&cfg.language);
    if configured
        .as_deref()
        .is_some_and(|language| !language.eq_ignore_ascii_case("en"))
    {
        return configured;
    }

    first_non_empty([pdf_language, llm_language, configured])
}

fn extract_pdf_metadata(pdf_bytes: &[u8]) -> BookMetadata {
    // XMP packets are UTF-8 XML; PDF Info strings are decoded directly from
    // bytes so UTF-16 and PDFDocEncoding values are not damaged by a lossy
    // whole-file string conversion.
    let pdf_text = String::from_utf8_lossy(pdf_bytes);
    let strings: &[u8] = if is_encrypted(pdf_bytes) {
        &[]
    } else {
        pdf_bytes
    };
    let info = find_pdf_info_dictionary(strings);
    let mut metadata = BookMetadata {
        title: find_pdf_string(info, "Title").or_else(|| find_xml_text(&pdf_text, "dc:title")),
        author: find_pdf_string(info, "Author").or_else(|| find_xml_text(&pdf_text, "dc:creator")),
        language: find_pdf_string(strings, "Lang")
            .or_else(|| find_xml_text(&pdf_text, "dc:language")),
        publisher: find_pdf_string(info, "Publisher")
            .or_else(|| find_xml_text(&pdf_text, "dc:publisher")),
        description: find_pdf_string(info, "Subject")
            .or_else(|| find_xml_text(&pdf_text, "dc:description")),
        subjects: Vec::new(),
    };

    if let Some(keywords) =
        find_pdf_string(info, "Keywords").or_else(|| find_xml_text(&pdf_text, "pdf:Keywords"))
    {
        push_subjects(&mut metadata.subjects, split_keywords(&keywords));
    }

    push_subjects(
        &mut metadata.subjects,
        find_xml_bag_items(&pdf_text, "dc:subject"),
    );
    metadata
}

fn infer_ocr_cover_metadata(ocr_payload: &MistralOcrResponse) -> BookMetadata {
    let lines = cover_candidate_lines(ocr_payload);
    let title = infer_cover_title(&lines);
    let author = infer_cover_author(&lines, title.as_deref());

    BookMetadata {
        title,
        author,
        ..BookMetadata::default()
    }
}

fn cover_candidate_lines(ocr_payload: &MistralOcrResponse) -> Vec<String> {
    let mut pages = ocr_payload.pages.iter().collect::<Vec<_>>();
    pages.sort_by_key(|page| page.index);

    pages
        .into_iter()
        .take(1)
        .flat_map(|page| page.markdown.lines())
        .filter_map(clean_cover_line)
        .take(24)
        .collect()
}

fn infer_cover_title(lines: &[String]) -> Option<String> {
    lines
        .iter()
        .find(|line| !is_author_marker_line(line) && !is_cover_noise(line))
        .and_then(|line| clean_metadata_value(line))
}

fn infer_cover_author(lines: &[String], title: Option<&str>) -> Option<String> {
    if let Some(author) = lines.iter().find_map(|line| author_from_marker_line(line)) {
        return Some(author);
    }

    let start = title
        .and_then(|title| lines.iter().position(|line| line == title))
        .map(|index| index + 1)
        .unwrap_or(1);

    lines
        .iter()
        .skip(start)
        .take(6)
        .find(|line| looks_like_person_name(line))
        .and_then(|line| clean_metadata_value(line))
}

fn clean_cover_line(raw: &str) -> Option<String> {
    let mut line = raw.trim();
    if line.is_empty() || line.starts_with("![") || line.starts_with('|') {
        return None;
    }

    while let Some(stripped) = line.strip_prefix('#') {
        line = stripped.trim_start();
    }

    line = line
        .trim_start_matches(['>', '-', '*', '+'])
        .trim()
        .trim_matches(['*', '_', '`'])
        .trim();

    if let Some(link_text) = markdown_link_text(line) {
        line = link_text;
    }

    if line.starts_with('<') && line.ends_with('>') || line.contains("</") {
        return None;
    }

    clean_metadata_value(line).filter(|value| !is_cover_noise(value))
}

fn markdown_link_text(line: &str) -> Option<&str> {
    let close = line.strip_prefix('[')?.find(']')? + 1;
    let after = line.get(close + 1..)?.trim_start();
    after.starts_with('(').then_some(line.get(1..close)?)
}

fn author_from_marker_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let lowered = trimmed.to_ascii_lowercase();
    for marker in [
        "by ",
        "author:",
        "written by ",
        "edited by ",
        "translated by ",
    ] {
        if lowered.starts_with(marker) {
            let author = trimmed.get(marker.len()..)?.trim();
            return clean_metadata_value(author);
        }
    }

    None
}

fn is_author_marker_line(line: &str) -> bool {
    author_from_marker_line(line).is_some()
}

fn looks_like_person_name(line: &str) -> bool {
    if is_cover_noise(line) || line.contains(':') || line.ends_with('?') || line.ends_with('!') {
        return false;
    }

    let words = line.split_whitespace().collect::<Vec<_>>();
    if !(2..=6).contains(&words.len()) {
        return false;
    }

    words.iter().all(|word| {
        let cleaned = word.trim_matches(|ch: char| matches!(ch, ',' | '.' | '-' | '’' | '\''));
        if cleaned.is_empty() || cleaned.chars().any(|ch| ch.is_ascii_digit()) {
            return false;
        }

        let lower = cleaned.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "de" | "del" | "da" | "van" | "von" | "la" | "le"
        ) {
            return true;
        }

        cleaned
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_uppercase())
            || cleaned.chars().all(|ch| ch.is_ascii_uppercase())
    })
}

fn is_cover_noise(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    if lower.len() <= 2 && lower.chars().all(|ch| ch.is_ascii_digit()) {
        return true;
    }

    lower.starts_with("isbn")
        || lower.starts_with("chapter ")
        || lower == "contents"
        || lower == "table of contents"
        || lower.contains("all rights reserved")
        || lower.contains("copyright")
        || lower.contains('\u{a9}')
        || lower.contains("www.")
        || lower.contains("http://")
        || lower.contains("https://")
}

const MAX_PDF_INFO_STRING_BYTES: usize = 64 * 1024;

/// Such a file opens without a password if it only forbids printing or copying,
/// but its strings are scrambled all the same. The XMP data can still be readable.
fn is_encrypted(pdf_bytes: &[u8]) -> bool {
    regex::bytes::Regex::new(r"(?-u)/Encrypt\s*(?:\d+\s+\d+\s+R\b|<<)")
        .is_ok_and(|regex| regex.is_match(pdf_bytes))
}

/// The dictionary with the title and author of the document. Every bookmark has a
/// title too, so a search through the whole file could end at the first chapter.
///
/// Empty when the file keeps it in a compressed stream, and the whole file when no
/// trailer mentions one.
fn find_pdf_info_dictionary(pdf_bytes: &[u8]) -> &[u8] {
    // An edited PDF appends newer versions, so the last match counts.
    let last_match = |pattern: &str| {
        let regex = regex::bytes::Regex::new(pattern).ok()?;
        let captures = regex.captures_iter(pdf_bytes).last()?;
        Some(captures.get(1)?.as_bytes())
    };

    let Some(reference) = last_match(r"(?-u)/Info\s+(\d+\s+\d+)\s+R\b") else {
        return pdf_bytes;
    };
    let id = String::from_utf8_lossy(reference);
    let id = id.split_whitespace().collect::<Vec<_>>().join(r"\s+");
    last_match(&format!(r"(?s-u)\b{id}\s+obj\b(.*?)\bendobj")).unwrap_or_default()
}

/// Looks in the bytes rather than in text: PDF Info strings are often UTF-16,
/// which does not survive a conversion to UTF-8.
fn find_pdf_string(pdf_bytes: &[u8], key: &str) -> Option<String> {
    let needle = format!("/{key}");
    let needle_bytes = needle.as_bytes();
    let mut search_from = 0;

    while let Some(relative) = find_bytes(&pdf_bytes[search_from..], needle_bytes) {
        let match_start = search_from + relative;
        let after_key = match_start + needle_bytes.len();
        let boundary_ok = after_key >= pdf_bytes.len()
            || matches!(
                pdf_bytes[after_key],
                b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\x00' | b'(' | b'<' | b'[' | b'/'
            );
        if boundary_ok {
            let mut value_start = after_key;
            while value_start < pdf_bytes.len() && is_pdf_whitespace(pdf_bytes[value_start]) {
                value_start += 1;
            }
            if value_start < pdf_bytes.len() {
                let decoded = if pdf_bytes[value_start] == b'(' {
                    parse_pdf_literal_string(pdf_bytes, value_start).map(|(bytes, _)| bytes)
                } else if pdf_bytes[value_start] == b'<'
                    && pdf_bytes.get(value_start + 1) != Some(&b'<')
                {
                    parse_pdf_hex_string(pdf_bytes, value_start).map(|(bytes, _)| bytes)
                } else {
                    None
                };
                if let Some(bytes) = decoded {
                    if let Some(value) =
                        decode_pdf_text(&bytes).and_then(|value| clean_metadata_value(&value))
                    {
                        return Some(value);
                    }
                }
            }
        }
        search_from = match_start + 1;
    }

    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn parse_pdf_literal_string(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if bytes.get(start) != Some(&b'(') {
        return None;
    }

    let mut decoded = Vec::new();
    let mut index = start + 1;
    let mut depth = 1_usize;

    while index < bytes.len() {
        if index.saturating_sub(start) > MAX_PDF_INFO_STRING_BYTES {
            return None;
        }

        let byte = bytes[index];
        match byte {
            b'\\' => {
                index += 1;
                let escaped = *bytes.get(index)?;
                match escaped {
                    b'n' => {
                        decoded.push(b'\n');
                        index += 1;
                    }
                    b'r' => {
                        decoded.push(b'\r');
                        index += 1;
                    }
                    b't' => {
                        decoded.push(b'\t');
                        index += 1;
                    }
                    b'b' => {
                        decoded.push(8);
                        index += 1;
                    }
                    b'f' => {
                        decoded.push(12);
                        index += 1;
                    }
                    b'(' | b')' | b'\\' => {
                        decoded.push(escaped);
                        index += 1;
                    }
                    b'\r' => {
                        index += 1;
                        if bytes.get(index) == Some(&b'\n') {
                            index += 1;
                        }
                    }
                    b'\n' => {
                        index += 1;
                    }
                    b'0'..=b'7' => {
                        let mut value = 0_u16;
                        let mut digits = 0;
                        while digits < 3 {
                            match bytes.get(index) {
                                Some(&digit @ b'0'..=b'7') => {
                                    value = value * 8 + u16::from(digit - b'0');
                                    index += 1;
                                    digits += 1;
                                }
                                _ => break,
                            }
                        }
                        decoded.push((value & 0xFF) as u8);
                    }
                    other => {
                        decoded.push(other);
                        index += 1;
                    }
                }
            }
            b'(' => {
                depth += 1;
                decoded.push(byte);
                index += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((decoded, index + 1));
                }
                decoded.push(byte);
                index += 1;
            }
            _ => {
                decoded.push(byte);
                index += 1;
            }
        }
    }

    None
}

fn parse_pdf_hex_string(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if bytes.get(start) != Some(&b'<') || bytes.get(start + 1) == Some(&b'<') {
        return None;
    }

    let mut digits = Vec::new();
    let mut index = start + 1;
    while index < bytes.len() {
        if index.saturating_sub(start) > MAX_PDF_INFO_STRING_BYTES {
            return None;
        }
        let byte = bytes[index];
        if byte == b'>' {
            break;
        }
        if is_pdf_whitespace(byte) {
            index += 1;
            continue;
        }
        if byte.is_ascii_hexdigit() {
            digits.push(byte);
            index += 1;
            continue;
        }
        return None;
    }
    if bytes.get(index) != Some(&b'>') {
        return None;
    }

    if digits.len() % 2 == 1 {
        digits.push(b'0');
    }
    let mut decoded = Vec::with_capacity(digits.len() / 2);
    for pair in digits.as_chunks::<2>().0 {
        let high = hex_value(pair[0])?;
        let low = hex_value(pair[1])?;
        decoded.push((high << 4) | low);
    }
    Some((decoded, index + 1))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
fn decode_pdf_string(raw: &[u8]) -> Option<String> {
    let decoded = if raw.first() == Some(&b'(') {
        parse_pdf_literal_string(raw, 0)?.0
    } else if raw.first() == Some(&b'<') && raw.get(1) != Some(&b'<') {
        parse_pdf_hex_string(raw, 0)?.0
    } else {
        return None;
    };
    decode_pdf_text(&decoded)
}

fn decode_pdf_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some(decode_utf16_units(rest, false));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some(decode_utf16_units(rest, true));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(String::from_utf8_lossy(rest).into_owned());
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.to_owned());
    }

    Some(decode_pdf_doc_encoding(bytes))
}

fn decode_utf16_units(bytes: &[u8], little_endian: bool) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|chunk| {
        if little_endian {
            u16::from_le_bytes(*chunk)
        } else {
            u16::from_be_bytes(*chunk)
        }
    });
    char::decode_utf16(units)
        .map(|character| character.unwrap_or('\u{FFFD}'))
        .collect()
}

/// PDFDocEncoding from 0x80 to 0xa0. Above that it matches Latin-1.
const PDF_DOC_ENCODING: [char; 33] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}',
    '\u{2039}', '\u{203a}', '\u{2212}', '\u{2030}', '\u{201e}', '\u{201c}', '\u{201d}', '\u{2018}',
    '\u{2019}', '\u{201a}', '\u{2122}', '\u{fb01}', '\u{fb02}', '\u{0141}', '\u{0152}', '\u{0160}',
    '\u{0178}', '\u{017d}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}', '\u{017e}', '\u{fffd}',
    '\u{20ac}',
];

fn decode_pdf_doc_encoding(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&byte| match byte {
            0x18 => '\u{02D8}',
            0x19 => '\u{02C7}',
            0x1A => '\u{02C6}',
            0x1B => '\u{02D9}',
            0x1C => '\u{02DD}',
            0x1D => '\u{02DB}',
            0x1E => '\u{02DA}',
            0x1F => '\u{02DC}',
            0x80..=0xA0 => PDF_DOC_ENCODING[usize::from(byte - 0x80)],
            other => char::from(other),
        })
        .collect()
}

fn find_xml_text(document: &str, tag: &str) -> Option<String> {
    let pattern = format!(
        r"(?s)<{}(?:\s[^>]*)?>\s*(?:(?:<rdf:(?:Alt|Seq|Bag)(?:\s[^>]*)?>\s*)?<rdf:li(?:\s[^>]*)?>)?\s*([^<]+)",
        regex::escape(tag)
    );
    let regex = Regex::new(&pattern).ok()?;
    let captures = regex.captures(document)?;
    clean_metadata_value(&xml_unescape(captures.get(1)?.as_str()))
}

fn find_xml_bag_items(document: &str, tag: &str) -> Vec<String> {
    let section_pattern = format!(
        r"(?s)<{}(?:\s[^>]*)?>(.*?)</{}>",
        regex::escape(tag),
        regex::escape(tag)
    );
    let Some(section_regex) = Regex::new(&section_pattern).ok() else {
        return Vec::new();
    };
    let Some(section) = section_regex
        .captures(document)
        .and_then(|captures| captures.get(1).map(|value| value.as_str()))
    else {
        return Vec::new();
    };
    let Some(item_regex) = Regex::new(r"(?s)<rdf:li(?:\s[^>]*)?>(.*?)</rdf:li>").ok() else {
        return Vec::new();
    };

    item_regex
        .captures_iter(section)
        .filter_map(|captures| captures.get(1))
        .filter_map(|value| clean_metadata_value(&xml_unescape(value.as_str())))
        .collect()
}

fn split_keywords(value: &str) -> Vec<String> {
    value
        .split([',', ';', '\n'])
        .filter_map(clean_metadata_value)
        .collect()
}

fn push_subjects(subjects: &mut Vec<String>, new_subjects: Vec<String>) {
    let mut seen = subjects
        .iter()
        .map(|subject| subject.to_ascii_lowercase())
        .collect::<HashSet<_>>();

    for subject in new_subjects {
        if let Some(cleaned) = clean_metadata_value(&subject) {
            if seen.insert(cleaned.to_ascii_lowercase()) {
                subjects.push(cleaned);
            }
        }
    }
}

fn first_non_empty<const N: usize>(values: [Option<String>; N]) -> Option<String> {
    values
        .into_iter()
        .find_map(|value| value.and_then(|value| clean_metadata_value(&value)))
}

fn missing_opt(value: Option<&str>) -> bool {
    value.and_then(clean_metadata_value).is_none()
}

pub(crate) fn is_xml_char(character: char) -> bool {
    matches!(character, '\u{9}' | '\u{A}' | '\u{D}')
        || matches!(
            character as u32,
            0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
        )
}

fn clean_metadata_value(value: &str) -> Option<String> {
    let filtered = value
        .chars()
        .map(|character| {
            if is_xml_char(character) && !character.is_control() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>();
    let cleaned = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(cleaned)
    }
}

fn xml_unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::{decode_pdf_string, extract_pdf_metadata, infer_ocr_cover_metadata};
    use crate::models::{MistralOcrResponse, OcrPage};

    #[test]
    fn extracts_pdf_info_metadata() {
        let pdf = br#"%PDF-1.4
1 0 obj
<< /Title (Example Book) /Author (Ada Lovelace) /Subject (A compact description) /Keywords (math, computing; history) /Lang (en-US) >>
endobj
"#;

        let metadata = extract_pdf_metadata(pdf);
        assert_eq!(metadata.title.as_deref(), Some("Example Book"));
        assert_eq!(metadata.author.as_deref(), Some("Ada Lovelace"));
        assert_eq!(
            metadata.description.as_deref(),
            Some("A compact description")
        );
        assert_eq!(metadata.language.as_deref(), Some("en-US"));
        assert_eq!(metadata.subjects, vec!["math", "computing", "history"]);
    }

    #[test]
    fn decodes_utf16_pdf_hex_string() {
        let decoded = decode_pdf_string(b"<FEFF00420061006500670075006E>");
        assert_eq!(decoded.as_deref(), Some("Baegun"));
    }

    fn pdf_with_info(title: &[u8], author: &[u8]) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n1 0 obj\n<< /Title ".to_vec();
        pdf.extend_from_slice(title);
        pdf.extend_from_slice(b" /Author ");
        pdf.extend_from_slice(author);
        pdf.extend_from_slice(b" >>\nendobj\n");
        pdf
    }

    #[test]
    fn decodes_utf16_big_endian_pdf_info_strings() {
        let pdf = pdf_with_info(
            b"(\xfe\xff\x00D\x00e\x00r\x00 \x00L\x00\xf6\x00w\x00e\x00 \x00\\(\x00B\x00a\x00n\x00d\x00 \x001\x00\\))",
            b"(\xfe\xff\x00K\x00\xe4\x00t\x00h\x00e\x00 \x00M\x00\xfc\x00l\x00l\x00e\x00r)",
        );
        let metadata = extract_pdf_metadata(&pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe (Band 1)"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));
    }

    #[test]
    fn decodes_utf16_little_endian_pdf_info_strings() {
        let mut title = vec![b'(', 0xFF, 0xFE];
        for unit in "Der Löwe".encode_utf16() {
            title.extend_from_slice(&unit.to_le_bytes());
        }
        title.push(b')');
        let mut author = vec![b'(', 0xFF, 0xFE];
        for unit in "Käthe Müller".encode_utf16() {
            author.extend_from_slice(&unit.to_le_bytes());
        }
        author.push(b')');

        let metadata = extract_pdf_metadata(&pdf_with_info(&title, &author));
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));
    }

    #[test]
    fn decodes_hex_utf16_pdf_info_strings() {
        let pdf = pdf_with_info(
            b"<feff0044006500720020004c00f600770065>",
            b"<feff004b00e40074006800650020004d00fc006c006c00650072>",
        );
        let metadata = extract_pdf_metadata(&pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));
    }

    #[test]
    fn decodes_octal_pdfdoc_encoding_and_utf16_octal_strings() {
        let pdf = pdf_with_info(
            b"(\\376\\377\\000D\\000e\\000r\\000 \\000L\\000\\366\\000w\\000e)",
            b"(K\\344the M\\374ller)",
        );
        let metadata = extract_pdf_metadata(&pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));
    }

    #[test]
    fn decodes_latin_pdfdoc_encoding_strings() {
        let pdf = pdf_with_info(b"(Der L\xf6we)", b"(K\xe4the M\xfcller)");
        let metadata = extract_pdf_metadata(&pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));
    }

    #[test]
    fn decodes_utf8_and_bom_pdf_info_strings() {
        let bom_pdf = pdf_with_info(
            b"(\xef\xbb\xbfDer L\xc3\xb6we)",
            b"(\xef\xbb\xbfK\xc3\xa4the M\xc3\xbcller)",
        );
        let metadata = extract_pdf_metadata(&bom_pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));

        let utf8_pdf = pdf_with_info(b"(Der L\xc3\xb6we)", b"(K\xc3\xa4the M\xc3\xbcller)");
        let metadata = extract_pdf_metadata(&utf8_pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Käthe Müller"));
    }

    #[test]
    fn keeps_balanced_parentheses_and_pdfdoc_punctuation() {
        let pdf = pdf_with_info(b"(Der L\xf6we (Band 1))", b"(\x18\x80\xa0)");
        let metadata = extract_pdf_metadata(&pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe (Band 1)"));
        assert_eq!(metadata.author.as_deref(), Some("\u{02D8}\u{2022}\u{20AC}"));
    }

    #[test]
    fn strips_xml_invalid_characters_from_pdf_info() {
        let pdf = pdf_with_info(
            b"(\xfe\xff\x00D\x00e\x00r\x00 \x00L\x00\xf6\x00w\x00e\x00\x01)",
            b"(Jane\x00 Doe)",
        );
        let metadata = extract_pdf_metadata(&pdf);
        assert_eq!(metadata.title.as_deref(), Some("Der Löwe"));
        assert_eq!(metadata.author.as_deref(), Some("Jane Doe"));
    }

    #[test]
    fn decodes_pdf_text_whatever_its_encoding() {
        let cases: [(&[u8], &str); 10] = [
            // UTF-16 with escapes, as macOS and LaTeX write it, and as raw bytes.
            (br"(\376\377\000B\000a\000e\000g\000u\000n)", "Baegun"),
            (b"(\xfe\xff\0B\0a\0e\0g\0u\0n)", "Baegun"),
            (b"(\xfe\xff\x30\x4b\x30\x6a)", "\u{304b}\u{306a}"),
            (b"<FEFF00420061006500670075006E>", "Baegun"),
            // UTF-8, with and without a byte order mark.
            (b"(\xef\xbb\xbfZ\xc3\xbcrich)", "Z\u{fc}rich"),
            (b"(Z\xc3\xbcrich)", "Z\u{fc}rich"),
            // PDFDocEncoding.
            (
                br"(Z\374rich \205 it\220s)",
                "Z\u{fc}rich \u{2013} it\u{2019}s",
            ),
            (b"<5AFC72696368>", "Z\u{fc}rich"),
            // Parentheses need no backslash as long as they come in pairs.
            (b"(Deep Work (2nd edition))", "Deep Work (2nd edition)"),
            (br"(Deep Work \(2nd edition\))", "Deep Work (2nd edition)"),
        ];

        for (raw, title) in cases {
            let pdf = [b"%PDF-1.4\n<< /Title ", raw, b" >>\n"].concat();
            let metadata = extract_pdf_metadata(&pdf);
            assert_eq!(metadata.title.as_deref(), Some(title), "for {raw:?}");
        }
    }

    #[test]
    fn bookmarks_do_not_name_the_book() {
        let pdf = b"%PDF-1.4
3 0 obj << /Title (Chapter One) /Parent 2 0 R >> endobj
9 0 obj << /Title (Draft) /Author (Cal Newport) >> endobj
trailer << /Root 1 0 R /Info 9 0 R >>
9 0 obj << /Title (Deep Work) /Author (Cal Newport) >> endobj
trailer << /Root 1 0 R /Info 9 0 R /Prev 42 >>";
        let metadata = extract_pdf_metadata(pdf);
        assert_eq!(metadata.title.as_deref(), Some("Deep Work"));
        assert_eq!(metadata.author.as_deref(), Some("Cal Newport"));

        // Object 5 is in a compressed stream, so the title comes from the XMP data.
        let pdf = b"%PDF-1.5
3 0 obj << /Title (Chapter One) /Parent 2 0 R >> endobj
<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Deep Work</rdf:li></rdf:Alt></dc:title>
7 0 obj << /Type /XRef /Info 5 0 R >> stream";
        assert_eq!(
            extract_pdf_metadata(pdf).title.as_deref(),
            Some("Deep Work")
        );
    }

    #[test]
    fn scrambled_strings_of_an_encrypted_pdf_are_left_out() {
        let pdf = b"%PDF-1.6
1 0 obj << /Type /Catalog /Lang (\x8f\x1b\xe2) >> endobj
9 0 obj << /Title (\xd1\x07\xae\x93\x5a) /Author (\x9e\x41) >> endobj
trailer << /Root 1 0 R /Info 9 0 R /Encrypt 8 0 R >>";
        let metadata = extract_pdf_metadata(pdf);
        assert_eq!(metadata.title, None);
        assert_eq!(metadata.author, None);
        assert_eq!(metadata.language, None);
    }

    #[test]
    fn control_characters_do_not_reach_the_epub() {
        let metadata = extract_pdf_metadata(b"<< /Title (Deep\0Work\x07) /Author (\0) >>");
        assert_eq!(metadata.title.as_deref(), Some("Deep Work"));
        assert_eq!(metadata.author, None);
    }

    #[test]
    fn infers_title_and_author_from_ocr_cover_page() {
        let metadata = infer_ocr_cover_metadata(&ocr_payload(
            "# The Analytical Engine\n\nby Ada Lovelace\n\n![Cover](cover.png)",
        ));

        assert_eq!(metadata.title.as_deref(), Some("The Analytical Engine"));
        assert_eq!(metadata.author.as_deref(), Some("Ada Lovelace"));
    }

    #[test]
    fn infers_author_from_name_after_cover_title() {
        let metadata =
            infer_ocr_cover_metadata(&ocr_payload("Deep Work\n\nCal Newport\n\nCopyright 2016"));

        assert_eq!(metadata.title.as_deref(), Some("Deep Work"));
        assert_eq!(metadata.author.as_deref(), Some("Cal Newport"));
    }

    #[test]
    fn existing_cached_ocr_payload_remains_readable() {
        let payload: MistralOcrResponse = serde_json::from_str(
            r##"{"pages":[{"index":0,"markdown":"# Cached Book"}],"model":"mistral-ocr-latest"}"##,
        )
        .expect("older cached payload should deserialize");

        assert_eq!(payload.pages.len(), 1);
    }

    fn ocr_payload(markdown: &str) -> MistralOcrResponse {
        MistralOcrResponse {
            pages: vec![OcrPage {
                index: 0,
                markdown: markdown.to_string(),
                images: Vec::new(),
                tables: Vec::new(),
                hyperlinks: Vec::new(),
                header: None,
                footer: None,
                dimensions: None,
            }],
            model: None,
            usage_info: None,
        }
    }
}
