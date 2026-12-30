use crate::errors::{BaegunError, Result};

const MAX_LANGUAGE_INPUT_LEN: usize = 64;

/// Normalises a language name or BCP-47 tag to a canonical tag such as `en`,
/// `de`, or `en-US`. Returns `None` for empty, over-long, or malformed input.
pub(crate) fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LANGUAGE_INPUT_LEN {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    let candidate = named_language(&lower).unwrap_or(trimmed);
    normalize_bcp47(candidate)
}

/// Chooses the explicit configured language, otherwise a detected book language,
/// otherwise English.
pub(crate) fn resolve(configured: &str, detected: Option<&str>) -> String {
    normalize_tag(configured)
        .or_else(|| detected.and_then(normalize_tag))
        .unwrap_or_else(|| "en".to_string())
}

/// A configured language is either empty (detect from the book) or an explicit
/// tag that must be valid before any network or cache work begins.
pub(crate) fn validate_configured(value: &str) -> Result<()> {
    if value.trim().is_empty() || normalize_tag(value).is_some() {
        return Ok(());
    }

    Err(BaegunError::bad_args(format!(
        "Unsupported language '{}': use a BCP-47 tag such as en, de, or ja, or omit the option to detect it.",
        value.trim()
    )))
}

fn normalize_bcp47(candidate: &str) -> Option<String> {
    let mut parts = candidate.split(['-', '_']);
    let primary = parts.next()?;
    if !(2..=8).contains(&primary.len())
        || !primary
            .chars()
            .all(|character| character.is_ascii_alphabetic())
    {
        return None;
    }

    let mut normalized = primary.to_ascii_lowercase();
    for part in parts {
        if part.is_empty()
            || part.len() > 8
            || !part
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
        {
            return None;
        }

        normalized.push('-');
        if part.len() == 4
            && part
                .chars()
                .all(|character| character.is_ascii_alphabetic())
        {
            normalized.push_str(&part[..1].to_ascii_uppercase());
            normalized.push_str(&part[1..].to_ascii_lowercase());
        } else if part.len() == 2
            && part
                .chars()
                .all(|character| character.is_ascii_alphabetic())
        {
            normalized.push_str(&part.to_ascii_uppercase());
        } else {
            normalized.push_str(&part.to_ascii_lowercase());
        }
    }

    Some(normalized)
}

fn named_language(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "afrikaans" => "af",
        "arabic" => "ar",
        "basque" => "eu",
        "bulgarian" => "bg",
        "catalan" => "ca",
        "chinese" => "zh",
        "croatian" => "hr",
        "czech" => "cs",
        "danish" => "da",
        "dutch" | "nederlands" => "nl",
        "english" => "en",
        "estonian" => "et",
        "finnish" => "fi",
        "french" | "français" | "francais" => "fr",
        "galician" => "gl",
        "german" | "deutsch" => "de",
        "greek" => "el",
        "hebrew" => "he",
        "hindi" => "hi",
        "hungarian" => "hu",
        "icelandic" => "is",
        "indonesian" => "id",
        "irish" => "ga",
        "italian" | "italiano" => "it",
        "japanese" | "日本語" => "ja",
        "korean" => "ko",
        "latin" => "la",
        "latvian" => "lv",
        "lithuanian" => "lt",
        "malay" => "ms",
        "norwegian" => "no",
        "persian" => "fa",
        "polish" => "pl",
        "portuguese" | "português" | "portugues" => "pt",
        "romanian" => "ro",
        "russian" => "ru",
        "serbian" => "sr",
        "slovak" => "sk",
        "slovenian" => "sl",
        "spanish" | "español" | "espanol" => "es",
        "swahili" => "sw",
        "swedish" => "sv",
        "tagalog" => "tl",
        "thai" => "th",
        "turkish" => "tr",
        "ukrainian" => "uk",
        "vietnamese" => "vi",
        "welsh" => "cy",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{normalize_tag, validate_configured};

    #[test]
    fn normalizes_tags_and_language_names() {
        assert_eq!(normalize_tag("en").as_deref(), Some("en"));
        assert_eq!(normalize_tag("English").as_deref(), Some("en"));
        assert_eq!(normalize_tag("de_DE").as_deref(), Some("de-DE"));
        assert_eq!(normalize_tag("zh-hans").as_deref(), Some("zh-Hans"));
        assert_eq!(normalize_tag("  ja ").as_deref(), Some("ja"));
        assert_eq!(normalize_tag("en\"><x"), None);
        assert_eq!(normalize_tag(""), None);
        assert_eq!(normalize_tag("e"), None);
    }

    #[test]
    fn rejects_invalid_configured_language() {
        assert!(validate_configured("").is_ok());
        assert!(validate_configured("en").is_ok());
        assert!(validate_configured("not a tag").is_err());
    }
}
