use crate::cache;
use crate::language;
use crate::mistral;
use crate::models::{BookMetadata, ConvertConfig, MistralOcrResponse, OcrBackend};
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
    let source_stem = cfg
        .input_pdf
        .file_stem()
        .and_then(|value| value.to_str())
        .and_then(clean_metadata_value);
    let cover_metadata = infer_ocr_cover_metadata(ocr_payload, source_stem.as_deref());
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

/// Metadata for paths that never call the OCR or chat services. Explicit
/// configuration still wins over embedded PDF metadata.
pub(crate) fn resolve_local_metadata(cfg: &ConvertConfig, pdf_bytes: &[u8]) -> BookMetadata {
    let pdf_metadata = extract_pdf_metadata(pdf_bytes);
    BookMetadata {
        title: first_non_empty([cfg.title.clone(), pdf_metadata.title]),
        author: first_non_empty([cfg.author.clone(), pdf_metadata.author]),
        language: resolve_language(cfg, pdf_metadata.language, None),
        publisher: first_non_empty([cfg.publisher.clone(), pdf_metadata.publisher]),
        description: pdf_metadata.description,
        subjects: pdf_metadata.subjects,
        year: pdf_metadata.year,
        isbn: pdf_metadata.isbn,
    }
}

/// Returns LLM-generated metadata, reusing a cached result when available so that
/// repeat conversions (including OCR cache hits) do not re-issue the chat request.
fn resolve_llm_metadata(
    cfg: &ConvertConfig,
    ocr_payload: &MistralOcrResponse,
    cache_key: &str,
    warnings: &mut Vec<String>,
) -> Option<BookMetadata> {
    // The enrichment request uses Mistral chat completions with the Mistral
    // credentials, so never send a key from another OCR provider there.
    if !llm_enrichment_allowed(cfg) {
        return None;
    }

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

fn llm_enrichment_allowed(cfg: &ConvertConfig) -> bool {
    cfg.provider == OcrBackend::Mistral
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
    let language_missing = cfg.language.trim().is_empty()
        && pdf_metadata
            .language
            .as_deref()
            .and_then(language::normalize_tag)
            .is_none();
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

    // Order per value: explicit config, the document's own PDF Info/XMP claim
    // (after rejecting office/file-name junk), model metadata, and only then the
    // weak guess from the first cover lines.
    BookMetadata {
        title: first_non_empty([
            cfg.title.clone(),
            pdf_metadata.title,
            llm_metadata.title,
            cover_metadata.title,
        ]),
        author: first_non_empty([
            cfg.author.clone(),
            pdf_metadata.author,
            llm_metadata.author,
            cover_metadata.author,
        ]),
        language: resolve_language(cfg, pdf_metadata.language, llm_metadata.language),
        publisher: first_non_empty([
            cfg.publisher.clone(),
            pdf_metadata.publisher,
            llm_metadata.publisher,
        ]),
        description: first_non_empty([pdf_metadata.description, llm_metadata.description]),
        subjects,
        year: first_non_empty([pdf_metadata.year, cover_metadata.year, llm_metadata.year]),
        isbn: first_non_empty([pdf_metadata.isbn, cover_metadata.isbn, llm_metadata.isbn]),
    }
}

fn resolve_language(
    cfg: &ConvertConfig,
    pdf_language: Option<String>,
    llm_language: Option<String>,
) -> Option<String> {
    let detected = pdf_language
        .as_deref()
        .and_then(language::normalize_tag)
        .or_else(|| llm_language.as_deref().and_then(language::normalize_tag));
    Some(language::resolve(&cfg.language, detected.as_deref()))
}

pub(crate) fn extract_pdf_metadata(pdf_bytes: &[u8]) -> BookMetadata {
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
        title: find_pdf_string(info, "Title")
            .or_else(|| find_xml_text(&pdf_text, "dc:title"))
            .filter(|title| !is_junk_pdf_title(title)),
        author: find_pdf_string(info, "Author")
            .or_else(|| find_xml_text(&pdf_text, "dc:creator"))
            .filter(|author| !is_junk_pdf_author(author)),
        language: find_pdf_string(strings, "Lang")
            .or_else(|| find_xml_text(&pdf_text, "dc:language")),
        publisher: find_pdf_string(info, "Publisher")
            .or_else(|| find_xml_text(&pdf_text, "dc:publisher")),
        description: find_pdf_string(info, "Subject")
            .or_else(|| find_xml_text(&pdf_text, "dc:description")),
        subjects: Vec::new(),
        year: find_xml_text(&pdf_text, "dc:date")
            .as_deref()
            .and_then(extract_year_from_text),
        isbn: find_xml_text(&pdf_text, "dc:identifier")
            .as_deref()
            .and_then(normalize_isbn),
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

fn infer_ocr_cover_metadata(
    ocr_payload: &MistralOcrResponse,
    source_stem: Option<&str>,
) -> BookMetadata {
    let lines = cover_candidate_lines(ocr_payload);
    let raw_title = infer_cover_title(&lines);
    let author = infer_cover_author(&lines, raw_title.as_deref())
        .map(|author| normalize_shouting_author(&author));
    let mut title = raw_title.map(|title| normalize_shouting_title(&title));
    let is_letter = lines.iter().any(|line| is_salutation_line(&line.text))
        && lines
            .iter()
            .any(|line| is_closing_line(&line.text) || is_signature_line(&line.text));
    let title_is_author = title.as_deref().is_some_and(|title| {
        author
            .as_deref()
            .is_some_and(|author| title.eq_ignore_ascii_case(author))
    });

    if is_letter || title_is_author {
        title = infer_letter_subject(&lines)
            .map(|subject| normalize_shouting_title(&subject))
            .or_else(|| source_stem.map(str::to_owned));
    }
    let imprint = extract_imprint_metadata(ocr_payload);

    BookMetadata {
        title,
        author,
        year: imprint.year,
        isbn: imprint.isbn,
        ..BookMetadata::default()
    }
}

const TITLE_SMALL_WORDS: &[&str] = &[
    // English function words already used for title casing.
    "a", "an", "and", "as", "at", "but", "by", "for", "from", "in", "into", "nor", "of", "on", "or",
    "per", "the", "to", "und", "via", "von",
    // German, French, Italian and Spanish articles, conjunctions and prepositions.
    "der", "die", "das", "des", "dem", "den", "ein", "eine", "oder", "zu", "im", "am", "le", "la",
    "les", "de", "du", "et", "un", "une", "il", "lo", "gli", "di", "del", "della", "e", "el",
    "los", "las", "y", "una",
];

const TITLE_ACRONYMS: &[&str] = &[
    "USA", "UK", "EU", "UN", "UNO", "FBI", "CIA", "NASA", "NATO", "DNA", "AIDS", "UNESCO", "USSR",
    "DDR", "BRD", "UFO",
];

/// Converts an all-caps title or cover line to title case. Words stay in
/// capitals only when they have no vowel (BBC, DNS, TV), are correctly written
/// Roman numerals (II, XIV), or are on the short well-known list (USA, FBI).
/// Small words stay capitalised at the start and end of a title and are
/// lowercased inside it.
fn normalize_shouting_title(value: &str) -> String {
    let has_letters = value.chars().any(|character| character.is_alphabetic());
    let has_lowercase = value.chars().any(|character| character.is_lowercase());
    if !has_letters || has_lowercase {
        return value.to_owned();
    }

    let words = value.split_whitespace().collect::<Vec<_>>();
    let normalized = words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let core = word.trim_matches(|character: char| !character.is_alphanumeric());
            if is_title_acronym(core) || is_roman_numeral_word(core) {
                return (*word).to_owned();
            }
            let lower = core.to_lowercase();
            if index > 0 && index + 1 < words.len() && TITLE_SMALL_WORDS.contains(&lower.as_str()) {
                return word.to_lowercase();
            }
            capitalize_word(word)
        })
        .collect::<Vec<_>>();
    normalized.join(" ")
}

/// Converts an all-caps personal name to title case. Names never keep a word
/// in capitals except initials (J., J.R.R.) and Roman numerals (VIII).
fn normalize_shouting_author(value: &str) -> String {
    let has_letters = value.chars().any(|character| character.is_alphabetic());
    let has_lowercase = value.chars().any(|character| character.is_lowercase());
    if !has_letters || has_lowercase {
        return value.to_owned();
    }

    value
        .split_whitespace()
        .map(|word| {
            let core = word.trim_matches(|character: char| !character.is_alphanumeric());
            if is_initial_word(core) || is_roman_numeral_word(core) {
                return word.to_owned();
            }
            capitalize_word(word)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_title_acronym(core: &str) -> bool {
    if core.is_empty() || !core.chars().all(char::is_alphabetic) {
        return false;
    }
    let upper = core.to_uppercase();
    if TITLE_ACRONYMS.contains(&upper.as_str()) {
        return true;
    }
    core.chars().count() >= 2 && !has_vowel(core)
}

fn has_vowel(core: &str) -> bool {
    // Treat Y as a vowel so ordinary words such as MY, SKY and WHY are title-cased.
    core.chars().any(|character| {
        character
            .to_lowercase()
            .any(|lower| matches!(lower, 'a' | 'e' | 'i' | 'o' | 'u' | 'y'))
    })
}

fn is_initial_word(core: &str) -> bool {
    let letters = core
        .chars()
        .filter(|character| character.is_alphabetic())
        .count();
    if letters == 1 && core.chars().all(char::is_alphabetic) {
        return true;
    }
    core.contains('.')
        && core
            .split('.')
            .filter(|part| !part.is_empty())
            .all(|part| part.chars().count() == 1 && part.chars().all(char::is_alphabetic))
}

/// Accepts canonical Roman numerals with a strict pattern and excludes short
/// English words that would otherwise look like numerals (MIX, DIM, LID, MILD).
fn is_roman_numeral_word(core: &str) -> bool {
    let upper = core.to_uppercase();
    if upper.chars().count() < 2
        || !upper
            .chars()
            .all(|character| matches!(character, 'M' | 'D' | 'C' | 'L' | 'X' | 'V' | 'I'))
        || matches!(upper.as_str(), "MIX" | "DIM" | "LID" | "MILD")
    {
        return false;
    }

    let mut rest = upper.as_str();
    for _ in 0..3 {
        match rest.strip_prefix('M') {
            Some(next) => rest = next,
            None => break,
        }
    }
    if rest.starts_with('M') {
        return false;
    }

    if rest.starts_with("CM") || rest.starts_with("CD") {
        rest = &rest[2..];
    } else {
        if let Some(next) = rest.strip_prefix('D') {
            rest = next;
        }
        for _ in 0..3 {
            match rest.strip_prefix('C') {
                Some(next) => rest = next,
                None => break,
            }
        }
        if rest.starts_with('C') {
            return false;
        }
    }

    if rest.starts_with("XC") || rest.starts_with("XL") {
        rest = &rest[2..];
    } else {
        if let Some(next) = rest.strip_prefix('L') {
            rest = next;
        }
        for _ in 0..3 {
            match rest.strip_prefix('X') {
                Some(next) => rest = next,
                None => break,
            }
        }
        if rest.starts_with('X') {
            return false;
        }
    }

    if rest.starts_with("IX") || rest.starts_with("IV") {
        rest = &rest[2..];
    } else {
        if let Some(next) = rest.strip_prefix('V') {
            rest = next;
        }
        for _ in 0..3 {
            match rest.strip_prefix('I') {
                Some(next) => rest = next,
                None => break,
            }
        }
        if rest.starts_with('I') {
            return false;
        }
    }

    rest.is_empty()
}

fn capitalize_word(word: &str) -> String {
    let mut result = String::with_capacity(word.len());
    let mut seen_letter = false;
    for character in word.chars() {
        if character.is_alphabetic() {
            if !seen_letter {
                result.extend(character.to_uppercase());
                seen_letter = true;
            } else {
                result.extend(character.to_lowercase());
            }
        } else {
            result.push(character);
        }
    }
    result
}

fn infer_letter_subject(lines: &[CoverLine]) -> Option<String> {
    for line in lines {
        let trimmed = line.text.trim();
        let lowered = trimmed.to_lowercase();
        for marker in ["betreff:", "subject:", "re:", "aw:"] {
            if lowered.starts_with(marker) {
                if let Some(subject) = trimmed
                    .get(marker.len()..)
                    .and_then(clean_metadata_value)
                    .filter(|value| !value.is_empty())
                {
                    return Some(subject);
                }
            }
        }
    }

    let salutation_index = lines
        .iter()
        .position(|line| is_salutation_line(&line.text))?;
    for line in lines
        .iter()
        .skip(1)
        .take(salutation_index.saturating_sub(1))
    {
        let text = line.text.trim();
        if text.chars().any(|character| character.is_ascii_digit())
            || is_cover_noise(text)
            || is_closing_line(text)
            || is_signature_line(text)
        {
            continue;
        }
        if text.split_whitespace().count() >= 2 {
            if let Some(subject) = clean_metadata_value(text) {
                return Some(subject);
            }
        }
    }

    None
}

#[derive(Debug, Clone)]
struct CoverLine {
    text: String,
    is_heading: bool,
}

fn cover_candidate_lines(ocr_payload: &MistralOcrResponse) -> Vec<CoverLine> {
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

fn extract_imprint_metadata(ocr_payload: &MistralOcrResponse) -> BookMetadata {
    let mut pages = ocr_payload.pages.iter().collect::<Vec<_>>();
    pages.sort_by_key(|page| page.index);

    let mut isbn = None;
    let mut year = None;
    let isbn_regex =
        Regex::new(r"(?i)\bISBN(?:-1[03])?\s*[:\-]?\s*((?:97[89])?(?:[\s\-]?\d){9}[\s\-]?[\dXx])")
            .ok();

    for page in pages.into_iter().take(6) {
        if isbn.is_none() {
            if let Some(regex) = &isbn_regex {
                for captures in regex.captures_iter(&page.markdown) {
                    if let Some(parsed) = captures
                        .get(1)
                        .and_then(|value| normalize_isbn(value.as_str()))
                    {
                        isbn = Some(parsed);
                        break;
                    }
                }
            }
        }
        if year.is_none() {
            year = extract_year_from_imprint_lines(&page.markdown);
        }
        if isbn.is_some() && year.is_some() {
            break;
        }
    }

    BookMetadata {
        year,
        isbn,
        ..BookMetadata::default()
    }
}

fn extract_year_from_imprint_lines(markdown: &str) -> Option<String> {
    const KEYWORDS: [&str; 10] = [
        "copyright",
        "©",
        "(c)",
        "first published",
        "published",
        "printed",
        "edition",
        "auflage",
        "erschienen",
        "imprint",
    ];
    for line in markdown.lines() {
        let lower = line.to_lowercase();
        if !KEYWORDS.iter().any(|keyword| lower.contains(keyword)) {
            continue;
        }
        for token in line.split(|character: char| !character.is_ascii_digit()) {
            if token.len() != 4 {
                continue;
            }
            let Ok(value) = token.parse::<u16>() else {
                continue;
            };
            if (1450..=2100).contains(&value) {
                return Some(token.to_string());
            }
        }
    }
    None
}

fn extract_year_from_text(value: &str) -> Option<String> {
    value
        .split(|character: char| !character.is_ascii_digit())
        .find(|token| token.len() == 4)
        .filter(|token| {
            token
                .parse::<u16>()
                .is_ok_and(|year| (1450..=2100).contains(&year))
        })
        .map(str::to_owned)
}

pub(crate) fn normalize_isbn(raw: &str) -> Option<String> {
    let cleaned = raw
        .chars()
        .filter_map(|character| {
            if character.is_ascii_digit() {
                Some(character)
            } else if matches!(character, 'X' | 'x') {
                Some('X')
            } else {
                None
            }
        })
        .collect::<String>();

    match cleaned.len() {
        10 => {
            if !cleaned[..9]
                .chars()
                .all(|character| character.is_ascii_digit())
            {
                return None;
            }
            let sum = cleaned
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    let value = character.to_digit(10).unwrap_or(10) as usize;
                    value * (10 - index)
                })
                .sum::<usize>();
            (sum % 11 == 0).then_some(cleaned)
        }
        13 => {
            if !cleaned.chars().all(|character| character.is_ascii_digit())
                || !(cleaned.starts_with("978") || cleaned.starts_with("979"))
            {
                return None;
            }
            let sum = cleaned
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    let digit = character.to_digit(10).unwrap_or(0) as usize;
                    if index % 2 == 0 {
                        digit
                    } else {
                        digit * 3
                    }
                })
                .sum::<usize>();
            (sum % 10 == 0).then_some(cleaned)
        }
        _ => None,
    }
}

fn infer_cover_title(lines: &[CoverLine]) -> Option<String> {
    // Headings are the strongest signal on a title page. Join consecutive
    // heading lines so a title split over two lines is kept whole.
    if let Some(start) = lines.iter().position(|line| {
        line.is_heading && !is_cover_noise(&line.text) && !is_salutation_line(&line.text)
    }) {
        let mut parts = Vec::new();
        for line in &lines[start..] {
            if !line.is_heading || is_cover_noise(&line.text) || is_salutation_line(&line.text) {
                break;
            }
            parts.push(line.text.clone());
            if parts.len() >= 3 {
                break;
            }
        }
        if let Some(title) = clean_metadata_value(&parts.join(" ")) {
            return Some(title);
        }
    }

    lines
        .iter()
        .find(|line| {
            !line.is_heading
                && !is_author_marker_line(&line.text)
                && !is_salutation_line(&line.text)
                && !is_closing_line(&line.text)
                && !is_signature_line(&line.text)
                && !is_cover_noise(&line.text)
        })
        .and_then(|line| clean_metadata_value(&line.text))
}

fn infer_cover_author(lines: &[CoverLine], title: Option<&str>) -> Option<String> {
    if let Some(author) = lines
        .iter()
        .find_map(|line| author_from_marker_line(&line.text))
    {
        return Some(author);
    }

    if let Some(author) = infer_signature_author(lines) {
        return Some(author);
    }

    let start = title
        .and_then(|title| lines.iter().position(|line| line.text == title))
        .map(|index| index + 1)
        .unwrap_or(1);

    lines
        .iter()
        .skip(start)
        .take(8)
        .find(|line| !line.is_heading && looks_like_person_name(&line.text))
        .and_then(|line| clean_author_value(&line.text))
}

fn clean_cover_line(raw: &str) -> Option<CoverLine> {
    let mut line = raw.trim();
    if line.is_empty() || line.starts_with("![") || line.starts_with('|') {
        return None;
    }

    let mut is_heading = false;
    while let Some(stripped) = line.strip_prefix('#') {
        is_heading = true;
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

    clean_metadata_value(line)
        .filter(|value| !is_cover_noise(value))
        .map(|text| CoverLine { text, is_heading })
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
            return clean_author_value(author);
        }
    }

    None
}

fn is_author_marker_line(line: &str) -> bool {
    author_from_marker_line(line).is_some()
}

fn infer_signature_author(lines: &[CoverLine]) -> Option<String> {
    for (index, line) in lines.iter().enumerate() {
        if !is_closing_line(&line.text) {
            continue;
        }

        if let Some(name) = name_after_signature_word(&line.text) {
            return Some(resolve_signature_name(lines, name));
        }

        if let Some(next) = lines.get(index + 1) {
            if let Some(name) = name_after_signature_word(&next.text) {
                return Some(resolve_signature_name(lines, name));
            }
            if looks_like_signature_name(&next.text) {
                return Some(resolve_signature_name(lines, next.text.clone()));
            }
        }
    }

    None
}

fn name_after_signature_word(line: &str) -> Option<String> {
    let trimmed = line.trim().trim_end_matches(',');
    let lowered = trimmed.to_lowercase();
    for marker in [
        "deine ",
        "dein ",
        "ihre ",
        "ihr ",
        "with love, ",
        "with love ",
        "love, ",
        "all the best, ",
        "your friend, ",
    ] {
        if lowered.starts_with(marker) {
            let rest = trimmed.get(marker.len()..).unwrap_or("").trim();
            if looks_like_signature_name(rest) {
                return Some(rest.to_owned());
            }
        }
    }
    None
}

fn resolve_signature_name(lines: &[CoverLine], signature_name: String) -> String {
    if let Some(first) = lines.first() {
        let first_word = first.text.split_whitespace().next().unwrap_or("");
        let signature_word = signature_name.split_whitespace().next().unwrap_or("");
        if !first.is_heading
            && first_word.eq_ignore_ascii_case(signature_word)
            && looks_like_person_name(&first.text)
        {
            if let Some(full_name) = clean_author_value(&first.text) {
                return full_name;
            }
        }
    }
    clean_author_value(&signature_name).unwrap_or(signature_name)
}

fn is_signature_line(line: &str) -> bool {
    name_after_signature_word(line).is_some()
}

fn looks_like_signature_name(line: &str) -> bool {
    let cleaned = line.trim().trim_end_matches(',');
    if cleaned.is_empty()
        || cleaned.len() > 80
        || is_cover_noise(cleaned)
        || is_salutation_line(cleaned)
        || is_closing_line(cleaned)
    {
        return false;
    }

    let words = cleaned.split_whitespace().collect::<Vec<_>>();
    if words.is_empty() || words.len() > 5 {
        return false;
    }

    words.iter().all(|word| {
        word.chars().all(|character| {
            character.is_alphabetic() || matches!(character, '-' | '\'' | '’' | '.')
        })
    })
}

fn is_salutation_line(line: &str) -> bool {
    let trimmed = line.trim().trim_end_matches(',');
    let lowered = trimmed.to_lowercase();
    [
        "liebe ",
        "lieber ",
        "liebes ",
        "sehr geehrte",
        "sehr geehrter",
        "hallo ",
        "dear ",
        "hello ",
        "hi ",
        "cher ",
        "chère ",
        "estimado",
        "estimada",
        "querido",
        "querida",
    ]
    .iter()
    .any(|prefix| lowered.starts_with(prefix))
}

fn is_closing_line(line: &str) -> bool {
    let trimmed = line.trim().trim_end_matches(',').to_lowercase();
    if trimmed.starts_with("deine ")
        || trimmed == "deine"
        || trimmed.starts_with("dein ")
        || trimmed == "dein"
        || trimmed.starts_with("ihre ")
        || trimmed == "ihre"
        || trimmed.starts_with("ihr ")
        || trimmed == "ihr"
    {
        return true;
    }

    [
        "herzliche grüße",
        "herzliche gruesse",
        "liebe grüße",
        "liebe gruesse",
        "freundliche grüße",
        "mit freundlichen grüßen",
        "viele grüße",
        "beste grüße",
        "mit besten grüßen",
        "sincerely",
        "yours sincerely",
        "yours truly",
        "best regards",
        "kind regards",
        "regards",
    ]
    .iter()
    .any(|closing| trimmed == *closing || trimmed.starts_with(&format!("{closing},")))
}

fn looks_like_person_name(line: &str) -> bool {
    if is_cover_noise(line)
        || is_salutation_line(line)
        || is_closing_line(line)
        || is_signature_line(line)
        || line.contains(':')
        || line.ends_with('?')
        || line.ends_with('!')
        || line.ends_with(',')
        || has_imprint_keyword(line)
    {
        return false;
    }

    let words = line.split_whitespace().collect::<Vec<_>>();
    if words.len() == 1 {
        return is_cjk_name_token(words[0]);
    }
    if !(2..=6).contains(&words.len()) {
        return false;
    }

    words.iter().all(|word| {
        let cleaned =
            word.trim_matches(|ch: char| matches!(ch, ',' | '.' | '-' | '’' | '\'' | '(' | ')'));
        if cleaned.is_empty()
            || cleaned.chars().any(|ch| ch.is_numeric())
            || has_imprint_keyword(cleaned)
        {
            return false;
        }

        let lower = cleaned.to_lowercase();
        if matches!(
            lower.as_str(),
            "de" | "del"
                | "da"
                | "van"
                | "von"
                | "la"
                | "le"
                | "der"
                | "den"
                | "di"
                | "du"
                | "jr"
                | "sr"
        ) {
            return true;
        }

        cleaned.chars().next().is_some_and(char::is_uppercase)
    })
}

fn is_cjk_name_token(token: &str) -> bool {
    let count = token.chars().count();
    (2..=8).contains(&count)
        && token.chars().all(|character| {
            matches!(
                character as u32,
                0x3040..=0x30ff
                    | 0x3400..=0x4dbf
                    | 0x4e00..=0x9fff
                    | 0xac00..=0xd7af
            )
        })
}

fn has_imprint_keyword(line: &str) -> bool {
    line.split(|character: char| !character.is_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .any(|word| {
            matches!(
                word.as_str(),
                "press"
                    | "publishing"
                    | "publishers"
                    | "publisher"
                    | "verlag"
                    | "editions"
                    | "edition"
                    | "books"
                    | "university"
                    | "institute"
                    | "society"
                    | "association"
                    | "verein"
                    | "stiftung"
                    | "gmbh"
                    | "ltd"
                    | "llc"
                    | "inc"
                    | "corp"
                    | "corporation"
                    | "media"
                    | "studio"
                    | "studios"
                    | "comics"
                    | "magazine"
                    | "review"
                    | "journal"
            )
        })
}

fn is_cover_noise(line: &str) -> bool {
    let trimmed = line.trim();
    let lower = trimmed.to_lowercase();
    if trimmed.len() <= 2 && trimmed.chars().all(|ch| ch.is_numeric()) {
        return true;
    }
    if trimmed
        .chars()
        .all(|ch| matches!(ch, '-' | '_' | '=' | '*' | '.' | ' '))
    {
        return true;
    }

    lower.starts_with("preprint ")
        || lower.starts_with("arxiv:")
        || lower.starts_with("doi:")
        || lower.starts_with("isbn")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.starts_with("chapter ")
        || lower == "contents"
        || lower == "table of contents"
        || lower.contains("all rights reserved")
        || lower.contains("copyright")
        || lower.contains('\u{a9}')
}

fn is_junk_pdf_title(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    const PLACEHOLDER_TITLE_PREFIXES: [&str; 3] = [
        "microsoft word - ",
        "microsoft powerpoint - ",
        "microsoft excel - ",
    ];
    if PLACEHOLDER_TITLE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }

    const PLACEHOLDER_TITLES: [&str; 14] = [
        "untitled",
        "untitled document",
        "unknown",
        "none",
        "null",
        "title",
        "book",
        "document",
        "doc",
        "scan",
        "cover",
        "page",
        "template",
        "new document",
    ];
    if PLACEHOLDER_TITLES.iter().any(|placeholder| {
        let Some(rest) = lower.strip_prefix(placeholder) else {
            return false;
        };
        let numbered = rest.trim_start_matches([' ', '-', '_']);
        rest.is_empty()
            || (!numbered.is_empty()
                && numbered.chars().all(|character| character.is_ascii_digit()))
    }) {
        return true;
    }

    const DOCUMENT_EXTENSIONS: [&str; 10] = [
        ".doc", ".docx", ".pdf", ".indd", ".odt", ".rtf", ".tex", ".ppt", ".pptx", ".txt",
    ];
    if DOCUMENT_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(extension))
    {
        return true;
    }

    trimmed.contains('\\')
        || trimmed.starts_with('/')
        || (trimmed.len() > 2 && trimmed.as_bytes()[1] == b':')
}

fn is_junk_pdf_author(value: &str) -> bool {
    let lower = value.trim().to_lowercase();
    lower.starts_with("microsoft ")
        || matches!(
            lower.as_str(),
            "administrator"
                | "admin"
                | "user"
                | "owner"
                | "author"
                | "unknown"
                | "none"
                | "null"
                | "windows user"
                | "your name"
                | "default"
        )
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

fn clean_author_value(value: &str) -> Option<String> {
    clean_metadata_value(value)
        .map(|author| author.trim_end_matches([',', ';']).trim().to_owned())
        .filter(|author| !author.is_empty())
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
    use super::{
        decode_pdf_string, extract_pdf_metadata, infer_ocr_cover_metadata, llm_enrichment_allowed,
        normalize_isbn, normalize_shouting_author, normalize_shouting_title, resolve_book_metadata,
        resolve_language,
    };
    use crate::models::{ConvertConfig, MistralOcrResponse, OcrBackend, OcrPage, TableFormat};
    use std::path::PathBuf;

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
    fn extracts_isbn_and_year_from_imprint() {
        let payload = ocr_payload(
            "# Cover Title\n\nCopyright © 2019 Example Press\n\nISBN 978-0-306-40615-7",
        );
        let metadata = infer_ocr_cover_metadata(&payload, None);
        assert_eq!(metadata.year.as_deref(), Some("2019"));
        assert_eq!(metadata.isbn.as_deref(), Some("9780306406157"));
    }

    #[test]
    fn validates_isbn_checksums() {
        assert_eq!(
            normalize_isbn("978-0-306-40615-7").as_deref(),
            Some("9780306406157")
        );
        assert_eq!(
            normalize_isbn("0-306-40615-2").as_deref(),
            Some("0306406152")
        );
        assert_eq!(normalize_isbn("978-0-306-40615-8"), None);
        assert_eq!(normalize_isbn("not an isbn"), None);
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
    fn ignores_office_and_placeholder_pdf_titles() {
        let pdf = br#"%PDF-1.4
<< /Title (Microsoft Word - alice_final_v3.doc) /Author (Administrator) >>
"#;
        let metadata = extract_pdf_metadata(pdf);
        assert_eq!(metadata.title, None);
        assert_eq!(metadata.author, None);

        let placeholder = br#"%PDF-1.4
<< /Title (Untitled) >>
"#;
        assert_eq!(extract_pdf_metadata(placeholder).title, None);
    }

    #[test]
    fn keeps_real_pdf_titles_that_begin_like_placeholders() {
        for title in [
            "Scandinavian Design",
            "Bookkeeping for Beginners",
            "Cover Her Face",
            "Pages from a Journal",
            "Documents of Rome",
            "Nonesuch",
            "Title IX",
            "Templates of Power",
        ] {
            let pdf = format!("%PDF-1.4\n<< /Title ({title}) >>\n");
            assert_eq!(
                extract_pdf_metadata(pdf.as_bytes()).title.as_deref(),
                Some(title),
                "real title was rejected: {title}"
            );
        }

        for placeholder in [
            "Untitled",
            "Untitled-1",
            "Untitled Document 2",
            "Document 3",
            "scan_0001",
            "Book1",
            "Page 4",
            "Cover",
            "Doc1",
            "Template",
            "New Document",
            "Title",
            "None",
            "Null",
            "Unknown",
            "Microsoft Word - alice_final_v3.doc",
            "Microsoft PowerPoint - deck",
            "Microsoft Excel - sheet",
        ] {
            let pdf = format!("%PDF-1.4\n<< /Title ({placeholder}) >>\n");
            assert_eq!(
                extract_pdf_metadata(pdf.as_bytes()).title,
                None,
                "placeholder was accepted: {placeholder}"
            );
        }
    }

    #[test]
    fn pdf_title_outranks_cover_guess() {
        let metadata = resolve_book_metadata(
            &test_config(),
            br#"%PDF-1.4
<< /Title (Quiet Lanes: Measuring Traffic) >>
"#,
            &ocr_payload("preprint 2611.00000v2 [physics.soc-ph]\n\n# A Different Heading"),
            "key",
            &mut Vec::new(),
        );

        assert_eq!(
            metadata.title.as_deref(),
            Some("Quiet Lanes: Measuring Traffic")
        );
    }

    #[test]
    fn joins_multiline_cover_title_and_ignores_junk_pdf_title() {
        let metadata = resolve_book_metadata(
            &test_config(),
            br#"%PDF-1.4
<< /Title (Microsoft Word - alice_final_v3.doc) >>
"#,
            &ocr_payload("# ALICE'S ADVENTURES\n\n# IN WONDERLAND\n\nBY LEWIS CARROLL"),
            "key",
            &mut Vec::new(),
        );

        assert_eq!(
            metadata.title.as_deref(),
            Some("Alice's Adventures in Wonderland")
        );
        assert_eq!(metadata.author.as_deref(), Some("Lewis Carroll"));
    }

    #[test]
    fn skips_preprint_stamp_and_uses_heading() {
        let metadata = infer_ocr_cover_metadata(
            &ocr_payload(
                "preprint 2611.00000v2 [physics.soc-ph] 3 Nov 2026\n\n# Quiet Lanes: Measuring Traffic",
            ),
            None,
        );

        assert_eq!(
            metadata.title.as_deref(),
            Some("Quiet Lanes: Measuring Traffic")
        );
    }

    #[test]
    fn letter_without_subject_uses_file_name_and_sender_as_author() {
        let metadata = infer_ocr_cover_metadata(
            &ocr_payload(
                "Anna Muster\nBeispielweg 3\n8000 Zürich\n\n12. März 1987\n\nLiebe Großmutter,\n\nvielen Dank für das Päckchen.\n\nHerzliche Grüße\n\nDeine Anna",
            ),
            Some("letter-german"),
        );

        assert_eq!(metadata.title.as_deref(), Some("letter-german"));
        assert_eq!(metadata.author.as_deref(), Some("Anna Muster"));
    }

    #[test]
    fn letter_with_subject_uses_subject_as_title() {
        let metadata = infer_ocr_cover_metadata(
            &ocr_payload(
                "Anna Muster\nBeispielweg 3\n8000 Zürich\n\n12. März 1987\n\nBetreff: Die Socken\n\nLiebe Großmutter,\n\nvielen Dank für das Päckchen.\n\nHerzliche Grüße\n\nDeine Anna",
            ),
            Some("letter-german"),
        );

        assert_eq!(metadata.title.as_deref(), Some("Die Socken"));
        assert_eq!(metadata.author.as_deref(), Some("Anna Muster"));
    }

    #[test]
    fn resolve_letter_without_subject_uses_input_file_stem() {
        let mut cfg = test_config();
        cfg.input_pdf = PathBuf::from("letter-german.pdf");
        let metadata = resolve_book_metadata(
            &cfg,
            b"%PDF-1.4\n",
            &ocr_payload(
                "Anna Muster\nBeispielweg 3\n8000 Zürich\n\n12. März 1987\n\nLiebe Großmutter,\n\nHerzliche Grüße\n\nDeine Anna",
            ),
            "key",
            &mut Vec::new(),
        );

        assert_eq!(metadata.title.as_deref(), Some("letter-german"));
        assert_eq!(metadata.author.as_deref(), Some("Anna Muster"));
    }

    #[test]
    fn does_not_treat_imprint_as_author() {
        let metadata = infer_ocr_cover_metadata(
            &ocr_payload("# HOUSEHOLD COOKERY\n\n![Cover](cover.png)\n\nKITCHEN PRESS"),
            None,
        );

        assert_eq!(metadata.title.as_deref(), Some("Household Cookery"));
        assert_eq!(metadata.author, None);
    }

    #[test]
    fn title_cases_shouting_cover_lines_and_names() {
        let cases = [
            (
                "# WAR AND PEACE\n\nLEO TOLSTOY",
                "War and Peace",
                "Leo Tolstoy",
            ),
            (
                "# THE BIG SLEEP\n\nRAYMOND CHANDLER",
                "The Big Sleep",
                "Raymond Chandler",
            ),
            ("# DER PROZESS\n\nFRANZ KAFKA", "Der Prozess", "Franz Kafka"),
            (
                "# LES MISÉRABLES\n\nVICTOR HUGO",
                "Les Misérables",
                "Victor Hugo",
            ),
            (
                "# THE FBI AND THE USA\n\nJ. EDGAR HOOVER",
                "The FBI and the USA",
                "J. Edgar Hoover",
            ),
            (
                "# HISTORY OF THE BBC\n\nASA BRIGGS",
                "History of the BBC",
                "Asa Briggs",
            ),
            (
                "# THE FBI FILES OF USA TODAY\n\nBY LEWIS CARROLL",
                "The FBI Files of USA Today",
                "Lewis Carroll",
            ),
        ];

        for (payload, expected_title, expected_author) in cases {
            let metadata = infer_ocr_cover_metadata(&ocr_payload(payload), None);
            assert_eq!(metadata.title.as_deref(), Some(expected_title), "{payload}");
            assert_eq!(
                metadata.author.as_deref(),
                Some(expected_author),
                "{payload}"
            );
        }

        assert_eq!(normalize_shouting_title("MIX AND MATCH"), "Mix and Match");
        assert_eq!(normalize_shouting_title("DIM LID MILD"), "Dim Lid Mild");
        assert_eq!(normalize_shouting_title("HENRY VIII"), "Henry VIII");
        assert_eq!(normalize_shouting_title("THE BBC AND TV"), "The BBC and TV");
        assert_eq!(
            normalize_shouting_title("DER MANN UND DAS MEER"),
            "Der Mann und das Meer"
        );
        assert_eq!(
            normalize_shouting_title("EL AMOR Y LA GUERRA"),
            "El Amor y la Guerra"
        );
        assert_eq!(
            normalize_shouting_title("LA VITA E BELLA"),
            "La Vita e Bella"
        );
        assert_eq!(normalize_shouting_author("HENRY VIII"), "Henry VIII");
        assert_eq!(
            normalize_shouting_author("J. EDGAR HOOVER"),
            "J. Edgar Hoover"
        );
        assert_eq!(
            normalize_shouting_author("J.R.R. TOLKIEN"),
            "J.R.R. Tolkien"
        );
    }

    #[test]
    fn infers_unicode_and_cjk_authors() {
        let western = infer_ocr_cover_metadata(&ocr_payload("# A Novel\n\nÉmile Zola"), None);
        assert_eq!(western.author.as_deref(), Some("Émile Zola"));

        let japanese = infer_ocr_cover_metadata(&ocr_payload("# 草枕\n\n夏目漱石"), None);
        assert_eq!(japanese.title.as_deref(), Some("草枕"));
        assert_eq!(japanese.author.as_deref(), Some("夏目漱石"));
    }

    #[test]
    fn strips_xml_control_characters_from_metadata() {
        let metadata = extract_pdf_metadata(b"%PDF-1.4\n<< /Title (A\x00 B) /Author (Ada) >>\n");
        assert_eq!(metadata.title.as_deref(), Some("A B"));
    }

    #[test]
    fn explicit_language_overrides_detected_language() {
        let mut cfg = test_config();
        cfg.language = "en".to_string();
        assert_eq!(
            resolve_language(&cfg, Some("fr".to_string()), None).as_deref(),
            Some("en")
        );

        cfg.language.clear();
        assert_eq!(
            resolve_language(&cfg, Some("fr".to_string()), Some("English".to_string())).as_deref(),
            Some("fr")
        );
        assert_eq!(
            resolve_language(&cfg, None, Some("English".to_string())).as_deref(),
            Some("en")
        );
        assert_eq!(
            resolve_language(&cfg, Some("en\"><x".to_string()), Some("ja".to_string())).as_deref(),
            Some("ja")
        );
        assert_eq!(
            resolve_language(&cfg, Some("en\"><x".to_string()), None).as_deref(),
            Some("en")
        );
    }

    #[test]
    fn infers_title_and_author_from_ocr_cover_page() {
        let metadata = infer_ocr_cover_metadata(
            &ocr_payload("# The Analytical Engine\n\nby Ada Lovelace\n\n![Cover](cover.png)"),
            None,
        );

        assert_eq!(metadata.title.as_deref(), Some("The Analytical Engine"));
        assert_eq!(metadata.author.as_deref(), Some("Ada Lovelace"));
    }

    #[test]
    fn infers_author_from_name_after_cover_title() {
        let metadata = infer_ocr_cover_metadata(
            &ocr_payload("Deep Work\n\nCal Newport\n\nCopyright 2016"),
            None,
        );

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

    fn test_config() -> ConvertConfig {
        ConvertConfig {
            input_pdf: PathBuf::from("in.pdf"),
            output_epub: PathBuf::from("out.epub"),
            api_key: None,
            provider: crate::models::OcrBackend::Mistral,
            model: "mistral-ocr-latest".to_string(),
            pages: None,
            title: None,
            author: None,
            language: "en".to_string(),
            publisher: None,
            table_format: TableFormat::Html,
            extract_header: true,
            extract_footer: true,
            include_images: true,
            comic_mode: false,
            cache_dir: PathBuf::from(".cache"),
            no_cache: true,
            validate: false,
            epubcheck_bin: "epubcheck".to_string(),
            epubcheck_timeout_secs: crate::DEFAULT_EPUBCHECK_TIMEOUT_SECS,
            keep_remote_file: false,
            fail_on_warn: false,
            debug_dir: None,
            quiet: true,
            verbose: false,
        }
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
    #[test]
    fn llm_enrichment_stays_on_mistral_provider() {
        let mut cfg = test_config();
        assert!(llm_enrichment_allowed(&cfg));
        cfg.provider = OcrBackend::LlamaParse;
        assert!(!llm_enrichment_allowed(&cfg));
    }
}
