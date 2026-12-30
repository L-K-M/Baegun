use crate::cache;
use crate::errors::{BaegunError, Result};
use crate::models::ConvertConfig;
use std::fs;
use std::path::Path;

/// Local, read-only facts needed to plan a PDF conversion before any network work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrPlanProbe {
    pub cache_disabled: bool,
    pub cache_hit: bool,
    pub cached_pages: Option<usize>,
    pub estimated_pages: Option<usize>,
}

/// Probes the OCR cache and estimates the page count of a PDF without contacting
/// the OCR service or writing anything.
pub fn probe_pdf_ocr_plan(cfg: &ConvertConfig, pdf_path: &Path) -> Result<OcrPlanProbe> {
    let pdf_bytes = fs::read(pdf_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            BaegunError::bad_args(format!("Input file does not exist: {}", pdf_path.display()))
        } else {
            BaegunError::bad_args(format!(
                "Failed reading input '{}': {error}",
                pdf_path.display()
            ))
        }
    })?;

    let estimated_pages = estimate_pdf_page_count(&pdf_bytes);

    if cfg.no_cache {
        return Ok(OcrPlanProbe {
            cache_disabled: true,
            cache_hit: false,
            cached_pages: None,
            estimated_pages,
        });
    }

    let cache_key = cache::compute_cache_key(cfg, &pdf_bytes);
    match cache::load_cached_ocr(cfg, &cache_key)? {
        Some(payload) => {
            let pages = payload.pages.len();
            Ok(OcrPlanProbe {
                cache_disabled: false,
                cache_hit: true,
                cached_pages: Some(pages),
                estimated_pages: Some(pages),
            })
        }
        None => Ok(OcrPlanProbe {
            cache_disabled: false,
            cache_hit: false,
            cached_pages: None,
            estimated_pages,
        }),
    }
}

/// Best-effort local page count from page objects, falling back to the largest
/// `/Count` page-tree entry for PDFs whose page objects are in compressed streams.
/// Returns `None` when no usable hint is found.
pub fn estimate_pdf_page_count(pdf_bytes: &[u8]) -> Option<usize> {
    let page_objects = count_page_objects(pdf_bytes);
    if page_objects > 0 {
        return Some(page_objects);
    }

    let max_count = max_pdf_count_value(pdf_bytes);
    (max_count > 0).then_some(max_count)
}

fn count_page_objects(bytes: &[u8]) -> usize {
    let token = b"/Type";
    let mut count = 0;
    let mut index = 0;
    while index + token.len() < bytes.len() {
        let Some(offset) = find_bytes(&bytes[index..], token) else {
            break;
        };
        let mut cursor = index + offset + token.len();
        if cursor < bytes.len() && is_pdf_whitespace(bytes[cursor]) {
            skip_pdf_whitespace(bytes, &mut cursor);
            if bytes[cursor..].starts_with(b"/Page") {
                let after = cursor + b"/Page".len();
                let boundary = after >= bytes.len() || !is_pdf_name_char(bytes[after]);
                if boundary {
                    count += 1;
                }
            }
        }
        index = index + offset + token.len();
    }
    count
}

fn max_pdf_count_value(bytes: &[u8]) -> usize {
    let token = b"/Count";
    let mut maximum = 0_usize;
    let mut index = 0;
    while index + token.len() < bytes.len() {
        let Some(offset) = find_bytes(&bytes[index..], token) else {
            break;
        };
        let mut cursor = index + offset + token.len();
        if cursor < bytes.len() && is_pdf_whitespace(bytes[cursor]) {
            skip_pdf_whitespace(bytes, &mut cursor);
            let start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > start {
                if let Ok(text) = std::str::from_utf8(&bytes[start..cursor]) {
                    if let Ok(value) = text.parse::<usize>() {
                        maximum = maximum.max(value);
                    }
                }
            }
        }
        index = index + offset + token.len();
    }
    maximum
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
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0')
}

fn skip_pdf_whitespace(bytes: &[u8], cursor: &mut usize) {
    while *cursor < bytes.len() && is_pdf_whitespace(bytes[*cursor]) {
        *cursor += 1;
    }
}

fn is_pdf_name_char(byte: u8) -> bool {
    !is_pdf_whitespace(byte)
        && !matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

#[cfg(test)]
mod tests {
    use super::{count_page_objects, estimate_pdf_page_count, max_pdf_count_value};

    #[test]
    fn counts_page_objects_but_not_page_tree_nodes() {
        let pdf = br#"
<< /Type /Pages /Count 2 /Kids [1 0 R 2 0 R] >>
<< /Type /Page /Parent 0 0 R >>
<< /Type /Page /Parent 0 0 R >>
"#;
        assert_eq!(count_page_objects(pdf), 2);
        assert_eq!(max_pdf_count_value(pdf), 2);
        assert_eq!(estimate_pdf_page_count(pdf), Some(2));
    }

    #[test]
    fn falls_back_to_count_when_page_objects_are_compressed() {
        let pdf = b"<< /Type /Pages /Count 42 /Kids [1 0 R] >>";
        assert_eq!(count_page_objects(pdf), 0);
        assert_eq!(estimate_pdf_page_count(pdf), Some(42));
    }

    #[test]
    fn returns_none_when_no_page_hint_exists() {
        assert_eq!(
            estimate_pdf_page_count(b"%PDF-1.4\nnot really a page tree"),
            None
        );
    }
}
