use crate::cache;
use crate::errors::{BaegunError, Result};
use crate::models::ConvertConfig;
use crate::pages::estimate_pdf_page_count;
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

