use baegun_core::{BaegunError, ConvertSummary, ErrorKind, ValidationResult};
use serde::Serialize;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct ValidationReport {
    pub passed: bool,
    pub errors: usize,
    pub warnings: usize,
}

impl From<&ValidationResult> for ValidationReport {
    fn from(validation: &ValidationResult) -> Self {
        Self {
            passed: validation.passed,
            errors: validation.errors,
            warnings: validation.warnings,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct BookReport {
    #[serde(rename = "type")]
    pub record_type: &'static str,
    pub input: String,
    pub output: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages_processed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_pages: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_ocr_pages: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_pages: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapters: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<ValidationReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_deleted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_seconds: Option<f64>,
}

impl BookReport {
    pub(crate) fn new(input: &Path, output: &Path, status: &'static str) -> Self {
        Self {
            record_type: "book",
            input: input.display().to_string(),
            output: output.display().to_string(),
            status,
            format: None,
            pages_processed: None,
            estimated_pages: None,
            estimated_ocr_pages: None,
            cached_pages: None,
            chapters: None,
            images: None,
            cache_hit: None,
            cache_disabled: None,
            validation: None,
            error_kind: None,
            message: None,
            source_deleted: None,
            elapsed_seconds: None,
        }
    }

    pub(crate) fn from_summary(input: &Path, summary: &ConvertSummary, elapsed: Duration) -> Self {
        let mut report = Self::new(input, &summary.output_path, "converted");
        report.pages_processed = Some(summary.pages_processed);
        report.chapters = Some(summary.chapters);
        report.images = Some(summary.images);
        report.cache_hit = Some(summary.cache_hit);
        report.validation = summary.validation.as_ref().map(ValidationReport::from);
        report.elapsed_seconds = Some(round_seconds(elapsed));
        report
    }

    pub(crate) fn from_error(
        input: &Path,
        output: &Path,
        error: &BaegunError,
        elapsed: Option<Duration>,
    ) -> Self {
        let mut report = Self::new(input, output, "failed");
        report.error_kind = Some(error_kind_name(error.kind));
        report.message = Some(error.message.clone());
        report.elapsed_seconds = elapsed.map(round_seconds);
        report
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct SummaryReport {
    #[serde(rename = "type")]
    pub record_type: &'static str,
    pub dry_run: bool,
    pub total: usize,
    pub converted: usize,
    pub skipped: usize,
    pub failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_api_key: Option<usize>,
    pub source_deleted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_delete_failures: Option<usize>,
    pub pages_processed: usize,
    pub chapters: usize,
    pub images: usize,
    pub cache_hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_ocr_pages: Option<usize>,
}

impl SummaryReport {
    pub(crate) fn new(dry_run: bool, total: usize) -> Self {
        Self {
            record_type: "summary",
            dry_run,
            total,
            converted: 0,
            skipped: 0,
            failed: 0,
            planned: None,
            needs_api_key: None,
            source_deleted: 0,
            source_delete_failures: None,
            pages_processed: 0,
            chapters: 0,
            images: 0,
            cache_hits: 0,
            estimated_ocr_pages: None,
        }
    }
}

pub(crate) fn error_kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::BadArgs => "bad_args",
        ErrorKind::Api => "api",
        ErrorKind::OcrSchema => "ocr_schema",
        ErrorKind::Epub => "epub",
        ErrorKind::Validation => "validation",
        ErrorKind::Internal => "internal",
    }
}

fn round_seconds(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1000.0).round() / 1000.0
}

pub(crate) fn emit_json<T: Serialize>(value: &T) {
    let Ok(line) = serde_json::to_string(value) else {
        return;
    };
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}
