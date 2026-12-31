use oxilangtag::LanguageTag;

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
    LanguageTag::parse_and_normalize(&candidate.replace('_', "-"))
        .ok()
        .map(LanguageTag::into_inner)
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
    fn incomplete_tags_are_rejected_or_skipped_during_detection() {
        for tag in ["en-a", "en-x", "de-DE-CH", "en-US-u", "de--DE"] {
            assert!(validate_configured(tag).is_err(), "{tag}");
            assert_eq!(super::resolve("", Some(tag)), "en", "{tag}");
        }
    }

    #[test]
    fn preserves_variants_extensions_and_private_use() {
        for tag in ["de-1901", "en-US-u-ca-gregory", "x-private", "en-x-print"] {
            assert_eq!(normalize_tag(tag).as_deref(), Some(tag));
        }
    }

    #[test]
    fn rejects_invalid_configured_language() {
        assert!(validate_configured("").is_ok());
        assert!(validate_configured("en").is_ok());
        assert!(validate_configured("not a tag").is_err());
    }
}
