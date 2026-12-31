mod cache;
mod cancel;
mod captions;
mod cbz;
mod comic_image;
mod epub;
mod errors;
mod inspect;
mod language;
mod line_layout;
mod llamaparse;
mod math;
mod metadata;
mod mistral;
mod models;
mod normalize;
mod notes;
mod output;
mod page_text;
mod pages;
mod pdf_comic;
mod provider;
mod remote;
mod sanitize;
mod service;
mod validate;

pub use cache::{
    cache_stats, clear_cache, eviction_warning, list_cache_entries, CacheClearSummary,
    CacheEntryInfo, CacheEntryKind, CacheStats, CacheStoreOutcome,
};
pub use cancel::CancelToken;
pub use errors::{BaegunError, ErrorKind, Result};
pub use inspect::{probe_pdf_ocr_plan, OcrPlanProbe};
pub use models::{
    BookMetadata, ConvertConfig, ConvertProgress, ConvertStage, ConvertSummary, MistralOcrResponse,
    OcrBackend, OcrImage, OcrPage, OcrTable, PageProgressionDirection, RemoteCleanup,
    RemoteCleanupStatus, SourceFormat, TableFormat, ValidationResult,
};
pub use pages::{
    estimate_ocr_cost_usd, estimate_pdf_page_count, PageSelection,
    DECEMBER_2026_OCR_USD_PER_1000_PAGES, OCR_PRICING_URL,
};
pub use validate::DEFAULT_EPUBCHECK_TIMEOUT_SECS;

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

pub fn detect_source_format(path: &Path) -> Result<SourceFormat> {
    if !path.exists() {
        return Err(BaegunError::bad_args(format!(
            "Input file does not exist: {}",
            path.display()
        )));
    }
    if !path.is_file() {
        return Err(BaegunError::bad_args(format!(
            "Input path is not a file: {}",
            path.display()
        )));
    }

    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| BaegunError::bad_args("Input must have a .pdf or .cbz extension."))?;
    let expected = match extension.as_str() {
        "pdf" => SourceFormat::Pdf,
        "cbz" => SourceFormat::Cbz,
        "cbr" | "rar" | "cb7" | "7z" => {
            return Err(BaegunError::bad_args(format!(
                "Unsupported input extension '.{extension}'; Baegun reads ZIP-based .cbz comics. Unpack and repackage this archive as a .cbz file."
            )))
        }
        _ => {
            return Err(BaegunError::bad_args(format!(
                "Unsupported input extension '.{extension}'; expected .pdf or .cbz."
            )))
        }
    };

    let mut file = fs::File::open(path).map_err(|error| {
        BaegunError::bad_args(format!(
            "Failed opening input '{}': {error}",
            path.display()
        ))
    })?;
    let mut signature = [0_u8; 8];
    let read = file.read(&mut signature).map_err(|error| {
        BaegunError::bad_args(format!(
            "Failed reading input '{}': {error}",
            path.display()
        ))
    })?;
    let signature = &signature[..read];
    let valid = match expected {
        SourceFormat::Pdf => signature.starts_with(b"%PDF-"),
        SourceFormat::Cbz => {
            signature.starts_with(b"PK\x03\x04")
                || signature.starts_with(b"PK\x05\x06")
                || signature.starts_with(b"PK\x07\x08")
        }
    };
    if !valid {
        if expected == SourceFormat::Cbz {
            if signature.starts_with(b"Rar!\x1a\x07") {
                return Err(BaegunError::bad_args(format!(
                    "Input '{}' is a RAR archive, not a ZIP-based CBZ. Unpack it and repackage the pages as a .cbz file.",
                    path.display()
                )));
            }
            if signature.starts_with(b"7z\xbc\xaf\x27\x1c") {
                return Err(BaegunError::bad_args(format!(
                    "Input '{}' is a 7z archive, not a ZIP-based CBZ. Unpack it and repackage the pages as a .cbz file.",
                    path.display()
                )));
            }
        }
        return Err(BaegunError::bad_args(format!(
            "Input '{}' does not have a valid {} signature.",
            path.display(),
            extension.to_ascii_uppercase()
        )));
    }
    Ok(expected)
}

pub fn convert_to_epub(cfg: &ConvertConfig) -> Result<ConvertSummary> {
    convert_to_epub_with_progress(cfg, |_| {})
}

pub fn convert_to_epub_with_progress<F>(
    cfg: &ConvertConfig,
    on_progress: F,
) -> Result<ConvertSummary>
where
    F: FnMut(&ConvertProgress),
{
    let cancel = CancelToken::new();
    convert_to_epub_with_progress_and_cancel(cfg, on_progress, &cancel)
}

/// Converts with progress callbacks and cooperative cancellation. Cancellation is
/// checked around network calls, retry sleeps, cache and packaging stages; a paid
/// OCR answer is stored in the cache before a pending cancellation stops the run.
pub fn convert_to_epub_with_progress_and_cancel<F>(
    cfg: &ConvertConfig,
    on_progress: F,
    cancel: &CancelToken,
) -> Result<ConvertSummary>
where
    F: FnMut(&ConvertProgress),
{
    let format = detect_source_format(&cfg.input_pdf)?;
    cancel::check_cancel(cancel)?;
    match format {
        SourceFormat::Pdf => convert_pdf_impl(cfg, on_progress, cancel),
        SourceFormat::Cbz => {
            if cfg.pages.is_some() {
                return Err(BaegunError::bad_args(
                    "Page selection is only supported for PDF input; CBZ archives are converted locally page by page.",
                ));
            }
            convert_cbz_impl(cfg, on_progress, cancel)
        }
    }
}

pub fn convert_pdf_to_epub(cfg: &ConvertConfig) -> Result<ConvertSummary> {
    convert_pdf_to_epub_with_progress(cfg, |_| {})
}

pub fn convert_pdf_to_epub_with_progress<F>(
    cfg: &ConvertConfig,
    on_progress: F,
) -> Result<ConvertSummary>
where
    F: FnMut(&ConvertProgress),
{
    if detect_source_format(&cfg.input_pdf)? != SourceFormat::Pdf {
        return Err(BaegunError::bad_args(
            "convert_pdf_to_epub requires a PDF input.",
        ));
    }
    let cancel = CancelToken::new();
    convert_pdf_impl(cfg, on_progress, &cancel)
}

fn convert_pdf_impl<F>(
    cfg: &ConvertConfig,
    mut on_progress: F,
    cancel: &CancelToken,
) -> Result<ConvertSummary>
where
    F: FnMut(&ConvertProgress),
{
    language::validate_configured(&cfg.language)?;
    if let Some(spec) = cfg.pages.as_deref() {
        PageSelection::parse(spec).map_err(BaegunError::bad_args)?;
    }
    cancel::check_cancel(cancel)?;
    let total_steps = if cfg.validate { 6 } else { 5 };

    emit_progress(
        &mut on_progress,
        ConvertStage::ReadingInput,
        1,
        total_steps,
        "Reading input PDF",
        None,
    );

    let (mut input_file, source_identity) =
        output::open_source_distinct_from_destination(&cfg.input_pdf, &cfg.output_epub)?;
    output::preflight_destination(&source_identity, &cfg.input_pdf, &cfg.output_epub)?;
    let mut pdf_bytes = Vec::new();
    input_file.read_to_end(&mut pdf_bytes).map_err(|error| {
        BaegunError::internal(format!(
            "Failed reading input PDF '{}': {error}",
            cfg.input_pdf.display()
        ))
    })?;

    let mut source_hasher = Sha256::new();
    source_hasher.update(&pdf_bytes);
    let source_hash = format!("{:x}", source_hasher.finalize());
    cancel::check_cancel(cancel)?;

    if cfg.comic_mode && cfg.pages.is_none() {
        if let Some(rendered) = pdf_comic::try_extract_local_comic(&pdf_bytes, cfg, &source_hash) {
            emit_progress(
                &mut on_progress,
                ConvertStage::Ocr,
                2,
                total_steps,
                "Reading embedded comic page images locally",
                Some(false),
            );
            emit_progress(
                &mut on_progress,
                ConvertStage::Normalize,
                3,
                total_steps,
                "Preparing local fixed-layout comic pages",
                Some(false),
            );
            emit_progress(
                &mut on_progress,
                ConvertStage::PackageEpub,
                4,
                total_steps,
                "Packaging fixed-layout EPUB",
                Some(false),
            );
            cancel::check_cancel(cancel)?;
            output::ensure_destination_is_distinct(
                &source_identity,
                &cfg.input_pdf,
                &cfg.output_epub,
            )?;
            let validation = epub::package_and_publish(
                &rendered,
                &cfg.output_epub,
                |temporary_path| {
                    if cfg.validate {
                        cancel::check_cancel(cancel)?;
                        emit_progress(
                            &mut on_progress,
                            ConvertStage::Validate,
                            5,
                            total_steps,
                            "Running epubcheck validation",
                            Some(false),
                        );
                        validate::run_epubcheck(
                            &cfg.epubcheck_bin,
                            temporary_path,
                            cfg.fail_on_warn,
                            Duration::from_secs(cfg.epubcheck_timeout_secs),
                        )
                        .map(Some)
                    } else {
                        Ok(None)
                    }
                },
                || {
                    output::ensure_destination_is_distinct(
                        &source_identity,
                        &cfg.input_pdf,
                        &cfg.output_epub,
                    )
                },
            )?;
            let summary = ConvertSummary {
                output_path: cfg.output_epub.clone(),
                remote_cleanup: RemoteCleanup::default(),
                pages_processed: rendered.chapters.len(),
                chapters: rendered.chapters.len(),
                images: rendered.images.len(),
                cache_hit: false,
                warnings: rendered.warnings,
                validation,
                title: rendered.title.clone(),
                author: rendered.author.clone(),
                language: rendered.language.clone(),
                publisher: rendered.publisher.clone(),
            };
            emit_progress(
                &mut on_progress,
                ConvertStage::Complete,
                total_steps,
                total_steps,
                "Conversion complete",
                Some(false),
            );
            return Ok(summary);
        }
    }

    emit_progress(
        &mut on_progress,
        ConvertStage::Ocr,
        2,
        total_steps,
        "Checking OCR cache",
        None,
    );

    let mut warnings = Vec::new();
    let cache_key = cache::compute_cache_key(cfg, &pdf_bytes);
    let (ocr_payload, cache_hit, remote_cleanup, mut warnings) = if let Some(cached) =
        cache::load_cached_ocr(cfg, &cache_key)?
    {
        emit_progress(
            &mut on_progress,
            ConvertStage::Ocr,
            2,
            total_steps,
            "Using cached OCR payload",
            Some(true),
        );
        (cached, true, RemoteCleanup::default(), Vec::new())
    } else {
        let source_filename = cfg
            .input_pdf
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("document.pdf");

        let ocr_message = match cfg.provider {
            OcrBackend::Mistral => "Uploading PDF and running Mistral OCR",
            OcrBackend::LlamaParse => "Uploading PDF and running LlamaParse OCR",
        };
        emit_progress(
            &mut on_progress,
            ConvertStage::Ocr,
            2,
            total_steps,
            ocr_message,
            Some(false),
        );

        cancel::check_cancel(cancel)?;
        let outcome =
            provider::provider_for(cfg.provider).run(cfg, &pdf_bytes, source_filename, cancel)?;
        store_fresh_ocr_cache(cfg, &cache_key, &outcome.payload, &mut warnings);
        warnings.extend(outcome.warnings);
        cancel::check_cancel(cancel)?;
        (outcome.payload, false, outcome.cleanup, warnings)
    };
    cancel::check_cancel(cancel)?;

    if let Some(debug_dir) = &cfg.debug_dir {
        fs::create_dir_all(debug_dir).map_err(|error| {
            BaegunError::internal(format!(
                "Failed creating debug directory '{}': {error}",
                debug_dir.display()
            ))
        })?;

        let ocr_debug_path = debug_dir.join("ocr_payload.json");
        let ocr_debug = serde_json::to_string_pretty(&ocr_payload).map_err(|error| {
            BaegunError::internal(format!("Failed serializing debug OCR payload: {error}"))
        })?;
        fs::write(&ocr_debug_path, ocr_debug).map_err(|error| {
            BaegunError::internal(format!(
                "Failed writing debug OCR payload '{}': {error}",
                ocr_debug_path.display()
            ))
        })?;
    }

    emit_progress(
        &mut on_progress,
        ConvertStage::Normalize,
        3,
        total_steps,
        "Resolving metadata, normalizing OCR output, and chapterizing content",
        Some(cache_hit),
    );

    cancel::check_cancel(cancel)?;
    let book_metadata =
        metadata::resolve_book_metadata(cfg, &pdf_bytes, &ocr_payload, &cache_key, &mut warnings);
    cancel::check_cancel(cancel)?;
    let rendered = normalize::normalize_to_rendered_book(
        &ocr_payload,
        cfg,
        &book_metadata,
        &cfg.input_pdf,
        &source_hash,
    )?;

    if let Some(debug_dir) = &cfg.debug_dir {
        let chapter_dump = rendered
            .chapters
            .iter()
            .map(|chapter| format!("# {}\n\n{}\n", chapter.title, chapter.markdown))
            .collect::<Vec<_>>()
            .join("\n\n");
        let chapter_debug_path = debug_dir.join("normalized_chapters.md");
        fs::write(&chapter_debug_path, chapter_dump).map_err(|error| {
            BaegunError::internal(format!(
                "Failed writing debug chapter dump '{}': {error}",
                chapter_debug_path.display()
            ))
        })?;
    }

    cancel::check_cancel(cancel)?;
    emit_progress(
        &mut on_progress,
        ConvertStage::PackageEpub,
        4,
        total_steps,
        "Packaging EPUB",
        Some(cache_hit),
    );

    output::ensure_destination_is_distinct(&source_identity, &cfg.input_pdf, &cfg.output_epub)?;
    let validation = epub::package_and_publish(
        &rendered,
        &cfg.output_epub,
        |temporary_path| {
            if cfg.validate {
                cancel::check_cancel(cancel)?;
                emit_progress(
                    &mut on_progress,
                    ConvertStage::Validate,
                    5,
                    total_steps,
                    "Running epubcheck validation",
                    Some(cache_hit),
                );

                validate::run_epubcheck(
                    &cfg.epubcheck_bin,
                    temporary_path,
                    cfg.fail_on_warn,
                    Duration::from_secs(cfg.epubcheck_timeout_secs),
                )
                .map(Some)
            } else {
                Ok(None)
            }
        },
        || {
            output::ensure_destination_is_distinct(
                &source_identity,
                &cfg.input_pdf,
                &cfg.output_epub,
            )
        },
    )?;

    warnings.extend(rendered.warnings);
    let summary = ConvertSummary {
        output_path: cfg.output_epub.clone(),
        remote_cleanup,
        pages_processed: ocr_payload.pages.len(),
        chapters: rendered.chapters.len(),
        images: rendered.images.len(),
        cache_hit,
        warnings,
        validation,
        title: rendered.title.clone(),
        author: rendered.author.clone(),
        language: rendered.language.clone(),
        publisher: rendered.publisher.clone(),
    };

    emit_progress(
        &mut on_progress,
        ConvertStage::Complete,
        total_steps,
        total_steps,
        "Conversion complete",
        Some(cache_hit),
    );

    Ok(summary)
}

fn convert_cbz_impl<F>(
    cfg: &ConvertConfig,
    mut on_progress: F,
    cancel: &CancelToken,
) -> Result<ConvertSummary>
where
    F: FnMut(&ConvertProgress),
{
    language::validate_configured(&cfg.language)?;
    cancel::check_cancel(cancel)?;
    let total_steps = if cfg.validate { 5 } else { 4 };
    emit_progress(
        &mut on_progress,
        ConvertStage::ReadingInput,
        1,
        total_steps,
        "Reading CBZ archive",
        Some(false),
    );

    let (_, source_identity) =
        output::open_source_distinct_from_destination(&cfg.input_pdf, &cfg.output_epub)?;
    emit_progress(
        &mut on_progress,
        ConvertStage::Normalize,
        2,
        total_steps,
        "Validating and ordering local CBZ pages",
        Some(false),
    );
    cancel::check_cancel(cancel)?;
    let (rendered, pages_processed, warnings) = cbz::load_cbz(cfg, cancel)?;
    cancel::check_cancel(cancel)?;

    emit_progress(
        &mut on_progress,
        ConvertStage::PackageEpub,
        3,
        total_steps,
        "Packaging fixed-layout EPUB",
        Some(false),
    );

    output::ensure_destination_is_distinct(&source_identity, &cfg.input_pdf, &cfg.output_epub)?;
    let validation = epub::package_and_publish(
        &rendered,
        &cfg.output_epub,
        |temporary_path| {
            if cfg.validate {
                cancel::check_cancel(cancel)?;
                emit_progress(
                    &mut on_progress,
                    ConvertStage::Validate,
                    4,
                    total_steps,
                    "Running epubcheck validation",
                    Some(false),
                );
                validate::run_epubcheck(
                    &cfg.epubcheck_bin,
                    temporary_path,
                    cfg.fail_on_warn,
                    Duration::from_secs(cfg.epubcheck_timeout_secs),
                )
                .map(Some)
            } else {
                Ok(None)
            }
        },
        || {
            output::ensure_destination_is_distinct(
                &source_identity,
                &cfg.input_pdf,
                &cfg.output_epub,
            )
        },
    )?;
    let summary = ConvertSummary {
        output_path: cfg.output_epub.clone(),
        remote_cleanup: RemoteCleanup::default(),
        pages_processed,
        chapters: rendered.chapters.len(),
        images: rendered.images.len(),
        cache_hit: false,
        warnings,
        validation,
        title: rendered.title.clone(),
        author: rendered.author.clone(),
        language: rendered.language.clone(),
        publisher: rendered.publisher.clone(),
    };
    emit_progress(
        &mut on_progress,
        ConvertStage::Complete,
        total_steps,
        total_steps,
        "Conversion complete",
        Some(false),
    );
    Ok(summary)
}

fn store_fresh_ocr_cache(
    cfg: &ConvertConfig,
    cache_key: &str,
    payload: &MistralOcrResponse,
    warnings: &mut Vec<String>,
) {
    match cache::store_cached_ocr(cfg, cache_key, payload) {
        Ok(outcome) => {
            if let Some(warning) = cache::eviction_warning(&outcome.evicted) {
                warnings.push(warning);
            }
        }
        Err(error) => warnings.push(format!(
            "The OCR result could not be cached ({}). The book was still converted, but the next run will not reuse this result.",
            error.message
        )),
    }
}

fn emit_progress<F>(
    on_progress: &mut F,
    stage: ConvertStage,
    step: usize,
    total_steps: usize,
    message: &str,
    cache_hit: Option<bool>,
) where
    F: FnMut(&ConvertProgress),
{
    on_progress(&ConvertProgress {
        stage,
        step,
        total_steps,
        message: message.to_string(),
        cache_hit,
    });
}

#[cfg(test)]
mod tests {
    use super::{store_fresh_ocr_cache, ConvertConfig, MistralOcrResponse, TableFormat};
    use std::fs;
    use std::path::PathBuf;

    fn config_with_cache(cache_dir: PathBuf) -> ConvertConfig {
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
            cache_dir,
            no_cache: false,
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

    #[test]
    fn failed_cache_write_becomes_warning_instead_of_error() {
        let root = std::env::temp_dir().join(format!(
            "baegun-cache-warning-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let cache_path = root.join("cache-is-a-file");
        fs::write(&cache_path, b"not a directory").unwrap();
        let cfg = config_with_cache(cache_path);
        let payload: MistralOcrResponse = serde_json::from_value(serde_json::json!({
            "pages": [{"index": 0, "markdown": "paid page"}]
        }))
        .unwrap();

        let mut warnings = Vec::new();
        store_fresh_ocr_cache(&cfg, "key", &payload, &mut warnings);

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("could not be cached"));
        let _ = fs::remove_dir_all(root);
    }
}
