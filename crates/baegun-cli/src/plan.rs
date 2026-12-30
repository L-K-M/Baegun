use baegun_core::{
    detect_source_format, probe_pdf_ocr_plan, BaegunError, ConvertConfig, OcrPlanProbe,
    SourceFormat,
};
use std::fs;
use std::path::{Path, PathBuf};

use crate::report::BookReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanAction {
    Convert,
    Skip,
    Invalid,
}

#[derive(Debug)]
pub(crate) struct PlannedBook {
    pub input: PathBuf,
    pub output: PathBuf,
    pub format: Option<SourceFormat>,
    pub action: PlanAction,
    pub ocr: Option<OcrPlanProbe>,
    pub error: Option<BaegunError>,
    pub needs_api_key: bool,
}

impl PlannedBook {
    pub(crate) fn estimated_ocr_pages(&self) -> usize {
        let Some(ocr) = self.ocr else {
            return 0;
        };
        if ocr.cache_hit || ocr.cache_disabled {
            return 0;
        }
        ocr.estimated_pages.unwrap_or(0)
    }

    pub(crate) fn to_report(&self) -> BookReport {
        let status = match self.action {
            PlanAction::Convert => "planned",
            PlanAction::Skip => "skipped",
            PlanAction::Invalid => "failed",
        };
        let mut report = BookReport::new(&self.input, &self.output, status);
        report.format = self.format.map(source_format_name);
        if let Some(ocr) = self.ocr {
            report.cache_hit = Some(ocr.cache_hit);
            report.cache_disabled = Some(ocr.cache_disabled);
            report.estimated_pages = ocr.estimated_pages;
            report.cached_pages = ocr.cached_pages;
            if self.action == PlanAction::Convert {
                let ocr_pages = if ocr.cache_hit || ocr.cache_disabled {
                    0
                } else {
                    ocr.estimated_pages.unwrap_or(0)
                };
                report.estimated_ocr_pages = Some(ocr_pages);
            }
            if self.needs_api_key {
                report.message =
                    Some("Needs MISTRAL_API_KEY or --api-key for uncached PDFs".to_string());
            }
        }
        if let Some(error) = &self.error {
            report.error_kind = Some(crate::report::error_kind_name(error.kind));
            report.message = Some(error.message.clone());
        }
        report
    }
}

pub(crate) fn plan_book(
    input: &Path,
    output: &Path,
    cfg: &ConvertConfig,
    skip_existing: bool,
) -> PlannedBook {
    let format = match detect_source_format(input) {
        Ok(format) => format,
        Err(error) => {
            return PlannedBook {
                input: input.to_path_buf(),
                output: output.to_path_buf(),
                format: None,
                action: PlanAction::Invalid,
                ocr: None,
                error: Some(error),
                needs_api_key: false,
            }
        }
    };

    if skip_existing && output_exists_as_file(output) {
        return PlannedBook {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            format: Some(format),
            action: PlanAction::Skip,
            ocr: None,
            error: None,
            needs_api_key: false,
        };
    }

    match format {
        SourceFormat::Cbz => PlannedBook {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            format: Some(format),
            action: PlanAction::Convert,
            ocr: None,
            error: None,
            needs_api_key: false,
        },
        SourceFormat::Pdf => match probe_pdf_ocr_plan(cfg, input) {
            Ok(ocr) => {
                let needs_api_key = !ocr.cache_hit && api_key_missing(cfg);
                PlannedBook {
                    input: input.to_path_buf(),
                    output: output.to_path_buf(),
                    format: Some(format),
                    action: PlanAction::Convert,
                    ocr: Some(ocr),
                    error: None,
                    needs_api_key,
                }
            }
            Err(error) => PlannedBook {
                input: input.to_path_buf(),
                output: output.to_path_buf(),
                format: Some(format),
                action: PlanAction::Invalid,
                ocr: None,
                error: Some(error),
                needs_api_key: false,
            },
        },
    }
}

pub(crate) fn render_plan_line(plan: &PlannedBook) -> String {
    match plan.action {
        PlanAction::Invalid => {
            let message = plan
                .error
                .as_ref()
                .map(|error| error.message.as_str())
                .unwrap_or("invalid input");
            format!(
                "invalid  {} -> {}: {}",
                plan.input.display(),
                plan.output.display(),
                message
            )
        }
        PlanAction::Skip => format!(
            "skip     {} -> {}  (output already exists)",
            plan.input.display(),
            plan.output.display()
        ),
        PlanAction::Convert => match plan.format {
            Some(SourceFormat::Cbz) => format!(
                "convert  {} -> {}  [cbz, local, no OCR]",
                plan.input.display(),
                plan.output.display()
            ),
            Some(SourceFormat::Pdf) => {
                let Some(ocr) = plan.ocr else {
                    return format!(
                        "convert  {} -> {}  [pdf]",
                        plan.input.display(),
                        plan.output.display()
                    );
                };
                let pages = ocr
                    .estimated_pages
                    .map(|pages| format!("{pages} pages"))
                    .unwrap_or_else(|| "pages unknown".to_string());
                let cache = if ocr.cache_disabled {
                    format!("OCR cache disabled, ~{pages} to upload")
                } else if ocr.cache_hit {
                    let cached = ocr.cached_pages.unwrap_or(0);
                    format!("OCR cache hit ({cached} pages, no upload)")
                } else {
                    format!("OCR cache miss, ~{pages} to upload")
                };
                let key_note = if plan.needs_api_key {
                    ", needs API key"
                } else {
                    ""
                };
                format!(
                    "convert  {} -> {}  [pdf, {pages}, {cache}{key_note}]",
                    plan.input.display(),
                    plan.output.display()
                )
            }
            None => format!(
                "convert  {} -> {}",
                plan.input.display(),
                plan.output.display()
            ),
        },
    }
}

fn api_key_missing(cfg: &ConvertConfig) -> bool {
    cfg.api_key
        .as_deref()
        .map(|value| value.trim().is_empty())
        .unwrap_or(true)
}

pub(crate) fn output_exists_as_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

pub(crate) fn source_format_name(format: SourceFormat) -> &'static str {
    match format {
        SourceFormat::Pdf => "pdf",
        SourceFormat::Cbz => "cbz",
    }
}
