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
        resolve_llm_metadata(cfg, ocr_payload, cache_key)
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
) -> Option<BookMetadata> {
    if let Some(cached) = cache::load_cached_metadata(cfg, cache_key) {
        return Some(cached);
    }

    let generated = mistral::generate_book_metadata(cfg, ocr_payload).ok()?;
    let _ = cache::store_cached_metadata(cfg, cache_key, &generated);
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
    let pdf_text = String::from_utf8_lossy(pdf_bytes);
    let mut metadata = BookMetadata {
        title: find_pdf_info_string(&pdf_text, "Title")
            .or_else(|| find_xml_text(&pdf_text, "dc:title"))
            .filter(|title| !is_junk_pdf_title(title)),
        author: find_pdf_info_string(&pdf_text, "Author")
            .or_else(|| find_xml_text(&pdf_text, "dc:creator"))
            .filter(|author| !is_junk_pdf_author(author)),
        language: find_pdf_info_string(&pdf_text, "Lang")
            .or_else(|| find_xml_text(&pdf_text, "dc:language")),
        publisher: find_pdf_info_string(&pdf_text, "Publisher")
            .or_else(|| find_xml_text(&pdf_text, "dc:publisher")),
        description: find_pdf_info_string(&pdf_text, "Subject")
            .or_else(|| find_xml_text(&pdf_text, "dc:description")),
        subjects: Vec::new(),
    };

    if let Some(keywords) = find_pdf_info_string(&pdf_text, "Keywords")
        .or_else(|| find_xml_text(&pdf_text, "pdf:Keywords"))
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

    BookMetadata {
        title,
        author,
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

fn find_pdf_info_string(pdf_text: &str, key: &str) -> Option<String> {
    let pattern = format!(r"/{}\s*(\((?:\\.|[^\\)])*\)|<[^>]+>)", regex::escape(key));
    let regex = Regex::new(&pattern).ok()?;
    let captures = regex.captures(pdf_text)?;
    decode_pdf_string(captures.get(1)?.as_str()).and_then(|value| clean_metadata_value(&value))
}

fn decode_pdf_string(raw: &str) -> Option<String> {
    if raw.starts_with('(') && raw.ends_with(')') {
        return Some(decode_pdf_literal_string(
            &raw[1..raw.len().saturating_sub(1)],
        ));
    }

    if raw.starts_with('<') && raw.ends_with('>') {
        return decode_pdf_hex_string(&raw[1..raw.len().saturating_sub(1)]);
    }

    None
}

fn decode_pdf_literal_string(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] != b'\\' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }

        index += 1;
        if index >= bytes.len() {
            break;
        }

        match bytes[index] {
            b'n' => decoded.push(b'\n'),
            b'r' => decoded.push(b'\r'),
            b't' => decoded.push(b'\t'),
            b'b' => decoded.push(8),
            b'f' => decoded.push(12),
            b'(' | b')' | b'\\' => decoded.push(bytes[index]),
            b'\r' | b'\n' => {
                while index + 1 < bytes.len() && matches!(bytes[index + 1], b'\r' | b'\n') {
                    index += 1;
                }
            }
            b'0'..=b'7' => {
                let start = index;
                while index + 1 < bytes.len()
                    && index + 1 - start < 3
                    && matches!(bytes[index + 1], b'0'..=b'7')
                {
                    index += 1;
                }
                if let Ok(value) = u8::from_str_radix(&raw[start..=index], 8) {
                    decoded.push(value);
                }
            }
            other => decoded.push(other),
        }

        index += 1;
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

fn decode_pdf_hex_string(raw: &str) -> Option<String> {
    let mut hex = raw
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect::<String>();
    if hex.len() % 2 == 1 {
        hex.push('0');
    }

    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for chunk in hex.as_bytes().chunks(2) {
        let pair = std::str::from_utf8(chunk).ok()?;
        bytes.push(u8::from_str_radix(pair, 16).ok()?);
    }

    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units = bytes[2..]
            .as_chunks()
            .0
            .iter()
            .map(|unit| u16::from_be_bytes(*unit))
            .collect::<Vec<_>>();
        return String::from_utf16(&units).ok();
    }

    Some(String::from_utf8_lossy(&bytes).into_owned())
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

fn clean_metadata_value(value: &str) -> Option<String> {
    let cleaned = value
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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
        decode_pdf_string, extract_pdf_metadata, infer_ocr_cover_metadata,
        normalize_shouting_author, normalize_shouting_title, resolve_book_metadata,
    };
    use crate::models::{ConvertConfig, MistralOcrResponse, OcrPage, TableFormat};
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
    fn decodes_utf16_pdf_hex_string() {
        let decoded = decode_pdf_string("<FEFF00420061006500670075006E>");
        assert_eq!(decoded.as_deref(), Some("Baegun"));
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

    fn test_config() -> ConvertConfig {
        ConvertConfig {
            input_pdf: PathBuf::from("in.pdf"),
            output_epub: PathBuf::from("out.epub"),
            api_key: None,
            model: "mistral-ocr-latest".to_string(),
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
}
