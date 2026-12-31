mod plan;
mod report;

use baegun_core::{
    cache_stats, clear_cache, convert_to_epub_with_progress, detect_source_format,
    estimate_ocr_cost_usd, estimate_pdf_page_count, list_cache_entries, BaegunError, ConvertConfig,
    ConvertStage, ConvertSummary, ErrorKind, OcrBackend, PageSelection, SourceFormat, TableFormat,
    DECEMBER_2026_OCR_USD_PER_1000_PAGES, OCR_PRICING_URL,
};
use clap::{ArgAction, Args, Parser, Subcommand};
use plan::{output_exists_as_file, plan_book, render_plan_line, source_format_name};
use report::{emit_json, error_kind_name, BookReport, SummaryReport};
use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_BATCH_JOBS: usize = 8;

const MAX_FILE_NAME_UNITS: usize = 255;
const EPUB_SUFFIX: &str = ".epub";

#[derive(Debug, Parser)]
#[command(name = "baegun")]
#[command(version)]
#[command(about = "Convert PDF and CBZ books to EPUB")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    Convert(ConvertArgs),
    #[command(name = "convert-batch")]
    ConvertBatch(ConvertBatchArgs),
    /// Inspect or clear cached PDF OCR results and generated metadata
    Cache(CacheArgs),
}

#[derive(Debug, Args)]
struct ConvertArgs {
    input: PathBuf,

    #[arg(short = 'o', long = "output")]
    output: Option<PathBuf>,

    #[command(flatten)]
    options: CommonConvertArgs,
}

#[derive(Debug, Args)]
struct ConvertBatchArgs {
    input_dir: PathBuf,

    #[arg(short = 'o', long = "output-dir")]
    output_dir: Option<PathBuf>,

    #[arg(long, action = ArgAction::SetTrue)]
    recursive: bool,

    #[arg(long = "skip-existing", action = ArgAction::SetTrue, help = "Skip books whose output EPUB already exists")]
    skip_existing: bool,

    #[arg(
        long,
        default_value_t = 1,
        value_name = "N",
        help = "Convert up to N books at once (1-8)"
    )]
    jobs: usize,

    #[command(flatten)]
    options: CommonConvertArgs,
}

#[derive(Debug, Args)]
struct CacheArgs {
    #[arg(long = "cache-dir", default_value = ".baegun-cache")]
    cache_dir: PathBuf,

    #[command(subcommand)]
    command: Option<CacheCommand>,
}

#[derive(Debug, Subcommand)]
enum CacheCommand {
    /// Show cache directory, entry counts and size
    Stats,
    /// List cached entries, newest first
    List,
    /// Remove generated cache entries
    Clear,
}

#[derive(Debug, Args, Clone)]
struct CommonConvertArgs {
    #[arg(long = "api-key")]
    api_key: Option<String>,

    #[arg(long, default_value_t = OcrBackend::Mistral, help = "OCR provider: mistral or llamaparse")]
    provider: OcrBackend,

    #[arg(long, default_value = "mistral-ocr-latest")]
    model: String,

    #[arg(
        long,
        value_name = "RANGE",
        help = "PDF-only 1-based pages to OCR, e.g. 1-10 or 1,3,5-7"
    )]
    pages: Option<String>,

    #[arg(long, action = ArgAction::SetTrue, help = "PDF-only: process only the first 10 pages")]
    preview: bool,

    #[arg(long, action = ArgAction::SetTrue, help = "Show estimated PDF page count and OCR cost without converting")]
    estimate: bool,

    #[arg(long)]
    title: Option<String>,

    #[arg(long)]
    author: Option<String>,

    #[arg(
        long,
        help = "Book language as a BCP-47 tag; omit to detect it from the book (defaults to en)"
    )]
    language: Option<String>,

    #[arg(long)]
    publisher: Option<String>,

    #[arg(long, default_value = "html")]
    table_format: String,

    // These default-on toggles take an explicit boolean value (`--include-images false`);
    // a plain `bool` flag would get `ArgAction::SetTrue` and could never be disabled.
    #[arg(long = "extract-header", default_value_t = true, action = ArgAction::Set, value_name = "BOOL")]
    extract_header: bool,

    #[arg(long = "extract-footer", default_value_t = true, action = ArgAction::Set, value_name = "BOOL")]
    extract_footer: bool,

    #[arg(long = "include-images", default_value_t = true, action = ArgAction::Set, value_name = "BOOL")]
    include_images: bool,

    #[arg(long = "cache-dir", default_value = ".baegun-cache")]
    cache_dir: PathBuf,

    #[arg(long = "no-cache", action = ArgAction::SetTrue)]
    no_cache: bool,

    #[arg(long, action = ArgAction::SetTrue)]
    validate: bool,

    #[arg(long = "epubcheck-bin", default_value = "epubcheck")]
    epubcheck_bin: String,

    #[arg(
        long = "epubcheck-timeout",
        default_value_t = 120,
        value_name = "SECONDS",
        help = "Stop epubcheck after this many seconds"
    )]
    epubcheck_timeout_secs: u64,

    #[arg(long = "debug-dir")]
    debug_dir: Option<PathBuf>,

    #[arg(long = "keep-remote-file", action = ArgAction::SetTrue)]
    keep_remote_file: bool,

    #[arg(long = "fail-on-warn", action = ArgAction::SetTrue)]
    fail_on_warn: bool,

    #[arg(long = "quiet", action = ArgAction::SetTrue)]
    quiet: bool,

    #[arg(long = "verbose", action = ArgAction::SetTrue)]
    verbose: bool,

    #[arg(long = "comic", action = ArgAction::SetTrue, help = "PDF-only comic mode: render each OCR page as a full-bleed image")]
    comic: bool,

    #[arg(long = "delete-source", action = ArgAction::SetTrue, help = "Delete the source book after successful conversion")]
    delete_source: bool,

    #[arg(long = "dry-run", action = ArgAction::SetTrue, help = "Show what would be converted and about how many OCR pages it needs, without uploading or writing anything")]
    dry_run: bool,

    #[arg(long = "json", action = ArgAction::SetTrue, help = "Print JSON Lines: one object per book (plus a summary object for batches)")]
    json: bool,
}

impl CommonConvertArgs {
    fn validate(&self) -> Result<(), BaegunError> {
        if self.quiet && self.verbose {
            return Err(BaegunError::bad_args(
                "--quiet and --verbose cannot be used together.",
            ));
        }
        Ok(())
    }
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Commands::Convert(args) => run_convert(args),
        Commands::ConvertBatch(args) => run_convert_batch(args),
        Commands::Cache(args) => run_cache(args),
    };

    match result {
        Ok(()) => {}
        Err(error) => {
            eprintln!("Error: {}", error.message);
            process::exit(error.kind.exit_code());
        }
    }
}

fn validate_epubcheck_timeout(options: &CommonConvertArgs) -> Result<(), BaegunError> {
    if options.epubcheck_timeout_secs == 0 {
        return Err(BaegunError::bad_args(
            "--epubcheck-timeout must be at least 1 second.",
        ));
    }
    Ok(())
}

struct SingleOutcome {
    format: SourceFormat,
    summary: ConvertSummary,
    elapsed: Duration,
}

#[derive(Debug)]
struct WorkItem {
    input: PathBuf,
    output: PathBuf,
}

#[derive(Debug)]
struct ScanOutcome {
    root: PathBuf,
    files: Vec<PathBuf>,
    skipped_symlinks: Vec<PathBuf>,
    warnings: Vec<String>,
}

enum OutcomeStatus {
    Converted,
    Skipped,
    Failed,
}

struct BookOutcome {
    input: PathBuf,
    output: PathBuf,
    status: OutcomeStatus,
    report: BookReport,
    summary: Option<ConvertSummary>,
    error: Option<BaegunError>,
    delete_error: Option<BaegunError>,
    sources_deleted: bool,
}

fn run_convert(args: ConvertArgs) -> Result<(), BaegunError> {
    args.options.validate()?;
    validate_epubcheck_timeout(&args.options)?;
    let input_path = args.input.clone();
    let output_epub = args
        .output
        .unwrap_or_else(|| default_single_output_path(&args.input));

    let api_key = resolve_api_key(args.options.api_key.clone(), args.options.provider);

    let table_format = args
        .options
        .table_format
        .parse::<TableFormat>()
        .map_err(BaegunError::bad_args)?;
    let pages = resolve_page_selection(&args.options)?;
    if args.options.estimate {
        return estimate_input(&args.input, pages.as_deref(), args.options.provider);
    }

    let json = args.options.json;
    let cfg = build_config(
        args.input,
        output_epub.clone(),
        &args.options,
        api_key,
        table_format,
        pages,
    );

    if args.options.dry_run {
        let plan = plan_book(&input_path, &output_epub, &cfg, false);
        if json {
            emit_json(&plan.to_report());
        } else {
            println!("{}", render_plan_line(&plan));
        }
        if let Some(error) = plan.error {
            return Err(error);
        }
        return Ok(());
    }

    let started = Instant::now();
    match run_single_conversion(&cfg) {
        Ok(outcome) => {
            let mut report =
                BookReport::from_summary(&input_path, &outcome.summary, outcome.elapsed);
            report.format = Some(source_format_name(outcome.format));
            if args.options.delete_source {
                match delete_source_file(&input_path, None, cfg.quiet) {
                    Ok(()) => report.source_deleted = Some(true),
                    Err(error) => {
                        report.source_deleted = Some(false);
                        report.error_kind = Some(error_kind_name(error.kind));
                        report.message = Some(error.message.clone());
                        if json {
                            emit_json(&report);
                        }
                        return Err(error);
                    }
                }
            }
            if json {
                emit_json(&report);
            }
            Ok(())
        }
        Err(error) => {
            if json {
                emit_json(&BookReport::from_error(
                    &input_path,
                    &output_epub,
                    &error,
                    Some(started.elapsed()),
                ));
            }
            Err(error)
        }
    }
}

fn run_convert_batch(args: ConvertBatchArgs) -> Result<(), BaegunError> {
    args.options.validate()?;
    validate_epubcheck_timeout(&args.options)?;
    if args.jobs == 0 || args.jobs > MAX_BATCH_JOBS {
        return Err(BaegunError::bad_args(format!(
            "--jobs must be between 1 and {MAX_BATCH_JOBS}, got {}.",
            args.jobs
        )));
    }
    if !args.input_dir.exists() {
        return Err(BaegunError::bad_args(format!(
            "Input directory does not exist: {}",
            args.input_dir.display()
        )));
    }

    if !args.input_dir.is_dir() {
        return Err(BaegunError::bad_args(format!(
            "Input path is not a directory: {}",
            args.input_dir.display()
        )));
    }

    let output_dir = args
        .output_dir
        .clone()
        .unwrap_or_else(|| args.input_dir.clone());

    let api_key = resolve_api_key(args.options.api_key.clone(), args.options.provider);

    let table_format = args
        .options
        .table_format
        .parse::<TableFormat>()
        .map_err(BaegunError::bad_args)?;
    let pages = resolve_page_selection(&args.options)?;

    let scan = collect_book_files(&args.input_dir, args.recursive)?;
    report_scan_diagnostics(&scan, &args.options);
    if scan.files.is_empty() {
        return Err(BaegunError::bad_args(format!(
            "No PDF or CBZ files found in '{}'.",
            args.input_dir.display()
        )));
    }
    if args.options.estimate {
        for input in &scan.files {
            estimate_input(input, pages.as_deref(), args.options.provider)?;
        }
        return Ok(());
    }

    if !args.options.quiet && !args.options.json {
        println!(
            "Found {} book file(s) in '{}'{}.",
            scan.files.len(),
            args.input_dir.display(),
            if args.recursive { " (recursive)" } else { "" }
        );
    }

    let mut used_outputs = HashSet::new();
    let items: Vec<WorkItem> = scan
        .files
        .into_iter()
        .map(|input| {
            let output = unique_batch_output_path(
                derive_batch_output_path(&input, &args.input_dir, &output_dir),
                &mut used_outputs,
            );
            WorkItem { input, output }
        })
        .collect();

    if args.options.dry_run {
        return run_batch_plan(
            &items,
            &args.options,
            api_key,
            table_format,
            pages,
            args.skip_existing,
        );
    }

    fs::create_dir_all(&output_dir).map_err(|error| {
        BaegunError::internal(format!(
            "Failed creating output directory '{}': {error}",
            output_dir.display()
        ))
    })?;

    if args.jobs > 1 {
        run_batch_parallel(
            &items,
            &args.options,
            api_key,
            table_format,
            pages,
            args.skip_existing,
            &scan.root,
            args.jobs,
        )
    } else {
        run_batch_serial(
            &items,
            &args.options,
            api_key,
            table_format,
            pages,
            args.skip_existing,
            &scan.root,
        )
    }
}

fn run_batch_plan(
    items: &[WorkItem],
    options: &CommonConvertArgs,
    api_key: Option<String>,
    table_format: TableFormat,
    pages: Option<String>,
    skip_existing: bool,
) -> Result<(), BaegunError> {
    let json = options.json;
    let quiet = options.quiet;
    let mut summary = SummaryReport::new(true, items.len());
    summary.planned = Some(0);
    summary.needs_api_key = Some(0);
    summary.estimated_ocr_pages = Some(0);
    let mut cached_pages = 0_usize;

    if !json && !quiet {
        println!(
            "Plan for {} book(s) (dry run, nothing will be uploaded or written):",
            items.len()
        );
    }

    for item in items {
        let cfg = build_config(
            item.input.clone(),
            item.output.clone(),
            options,
            api_key.clone(),
            table_format,
            pages.clone(),
        );
        let planned = plan_book(&item.input, &item.output, &cfg, skip_existing);
        match planned.action {
            plan::PlanAction::Convert => {
                summary.planned = Some(summary.planned.unwrap_or(0) + 1);
                if let Some(ocr) = planned.ocr {
                    if ocr.cache_hit {
                        cached_pages += ocr.cached_pages.unwrap_or(0);
                    }
                }
                let pages = planned.estimated_ocr_pages();
                summary.estimated_ocr_pages =
                    Some(summary.estimated_ocr_pages.unwrap_or(0) + pages);
                if planned.needs_api_key {
                    summary.needs_api_key = Some(summary.needs_api_key.unwrap_or(0) + 1);
                }
            }
            plan::PlanAction::Skip => summary.skipped += 1,
            plan::PlanAction::Invalid => summary.failed += 1,
        }

        if json {
            emit_json(&planned.to_report());
        } else if !quiet {
            println!("  {}", render_plan_line(&planned));
        }
    }

    if json {
        emit_json(&summary);
    } else if !quiet {
        let planned = summary.planned.unwrap_or(0);
        let estimated_pages = summary.estimated_ocr_pages.unwrap_or(0);
        let needs_key = summary.needs_api_key.unwrap_or(0);
        println!();
        let mut line = format!(
            "Plan: {planned} to convert, {} to skip, {} invalid.",
            summary.skipped, summary.failed
        );
        if estimated_pages > 0 || cached_pages > 0 {
            line.push_str(&format!(
                " Estimated OCR pages to upload: {estimated_pages} (cached pages: {cached_pages})."
            ));
        }
        if needs_key > 0 {
            line.push_str(&format!(" {needs_key} uncached PDF(s) need an API key."));
        }
        println!("{line}");
    }

    Ok(())
}

fn run_batch_serial(
    items: &[WorkItem],
    options: &CommonConvertArgs,
    api_key: Option<String>,
    table_format: TableFormat,
    pages: Option<String>,
    skip_existing: bool,
    root: &Path,
) -> Result<(), BaegunError> {
    let json = options.json;
    let quiet = options.quiet;
    let mut outcomes = Vec::with_capacity(items.len());

    for item in items {
        if skip_existing && output_exists_as_file(&item.output) {
            let outcome = skipped_outcome(item);
            print_outcome(&outcome, options, false, true);
            outcomes.push(outcome);
            continue;
        }

        let outcome = execute_item(
            item,
            options.clone(),
            api_key.clone(),
            table_format,
            pages.clone(),
            root,
            false,
        );
        print_outcome(&outcome, options, false, true);
        outcomes.push(outcome);
    }

    let converted = outcomes
        .iter()
        .filter(|outcome| matches!(outcome.status, OutcomeStatus::Converted))
        .count();
    let failures = outcome_failures(&outcomes);
    let delete_failures = outcome_delete_failures(&outcomes);
    let skipped = outcomes
        .iter()
        .filter(|outcome| matches!(outcome.status, OutcomeStatus::Skipped))
        .count();
    let mut summary = aggregate_outcomes(&outcomes, false, items.len());
    summary.converted = converted;
    summary.failed = failures.len() + delete_failures.len();
    summary.skipped = skipped;
    summary.source_delete_failures = Some(delete_failures.len());

    if json {
        emit_json(&summary);
    } else if !quiet {
        print_human_batch_summary(&summary, &failures, &delete_failures, true);
    }

    if failures.is_empty() && delete_failures.is_empty() {
        Ok(())
    } else {
        let mut all = failures;
        all.extend(delete_failures);
        Err(build_batch_failure_error(converted, &all))
    }
}

#[allow(clippy::too_many_arguments)]
fn run_batch_parallel(
    items: &[WorkItem],
    options: &CommonConvertArgs,
    api_key: Option<String>,
    table_format: TableFormat,
    pages: Option<String>,
    skip_existing: bool,
    root: &Path,
    jobs: usize,
) -> Result<(), BaegunError> {
    let workers = jobs.min(items.len()).max(1);
    let next_index = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<BookOutcome>>> =
        Mutex::new((0..items.len()).map(|_| None).collect());
    let print_lock = Mutex::new(());
    let quiet = options.quiet;
    let json = options.json;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next_index.fetch_add(1, Ordering::SeqCst);
                if index >= items.len() {
                    break;
                }
                let item = &items[index];
                let outcome = if skip_existing && output_exists_as_file(&item.output) {
                    skipped_outcome(item)
                } else {
                    execute_item(
                        item,
                        options.clone(),
                        api_key.clone(),
                        table_format,
                        pages.clone(),
                        root,
                        true,
                    )
                };
                {
                    let _guard = print_lock.lock().expect("print lock poisoned");
                    print_outcome(&outcome, options, true, false);
                    if json {
                        emit_json(&outcome.report);
                    }
                }
                results
                    .lock()
                    .expect("results lock poisoned")
                    .get_mut(index)
                    .expect("result slot exists")
                    .replace(outcome);
            });
        }
    });

    let outcomes: Vec<BookOutcome> = results
        .into_inner()
        .expect("results lock poisoned")
        .into_iter()
        .map(|outcome| outcome.expect("worker filled result slot"))
        .collect();
    let failures = outcome_failures(&outcomes);
    let delete_failures = outcome_delete_failures(&outcomes);
    let converted = outcomes
        .iter()
        .filter(|outcome| matches!(outcome.status, OutcomeStatus::Converted))
        .count();
    let skipped = outcomes
        .iter()
        .filter(|outcome| matches!(outcome.status, OutcomeStatus::Skipped))
        .count();
    let mut summary = aggregate_outcomes(&outcomes, false, items.len());
    summary.converted = converted;
    summary.skipped = skipped;
    summary.failed = failures.len() + delete_failures.len();
    summary.source_delete_failures = Some(delete_failures.len());

    if json {
        emit_json(&summary);
    } else if !quiet {
        print_human_batch_summary(&summary, &failures, &delete_failures, false);
    }

    if failures.is_empty() && delete_failures.is_empty() {
        Ok(())
    } else {
        let mut all = failures;
        all.extend(delete_failures);
        Err(build_batch_failure_error(converted, &all))
    }
}

fn skipped_outcome(item: &WorkItem) -> BookOutcome {
    let mut report = BookReport::new(&item.input, &item.output, "skipped");
    report.format = detect_source_format(&item.input)
        .ok()
        .map(source_format_name);
    BookOutcome {
        input: item.input.clone(),
        output: item.output.clone(),
        status: OutcomeStatus::Skipped,
        report,
        summary: None,
        error: None,
        delete_error: None,
        sources_deleted: false,
    }
}

fn execute_item(
    item: &WorkItem,
    options: CommonConvertArgs,
    api_key: Option<String>,
    table_format: TableFormat,
    pages: Option<String>,
    root: &Path,
    suppress_human: bool,
) -> BookOutcome {
    let mut cfg = build_config(
        item.input.clone(),
        item.output.clone(),
        &options,
        api_key,
        table_format,
        pages,
    );
    if suppress_human {
        cfg.quiet = true;
    }
    let started = Instant::now();
    match run_single_conversion(&cfg) {
        Ok(outcome) => {
            let mut report =
                BookReport::from_summary(&item.input, &outcome.summary, outcome.elapsed);
            report.format = Some(source_format_name(outcome.format));
            let mut sources_deleted = false;
            let mut delete_error = None;
            if options.delete_source {
                match delete_source_file(&item.input, Some(root), cfg.quiet) {
                    Ok(()) => {
                        sources_deleted = true;
                        report.source_deleted = Some(true);
                    }
                    Err(error) => {
                        if !cfg.quiet && !options.json {
                            eprintln!(
                                "Warning: converted '{}' but failed to delete source: {}",
                                item.input.display(),
                                error.message
                            );
                        }
                        report.source_deleted = Some(false);
                        report.error_kind = Some(error_kind_name(error.kind));
                        report.message = Some(error.message.clone());
                        delete_error = Some(error);
                    }
                }
            }
            BookOutcome {
                input: item.input.clone(),
                output: item.output.clone(),
                status: OutcomeStatus::Converted,
                report,
                summary: Some(outcome.summary),
                error: None,
                delete_error,
                sources_deleted,
            }
        }
        Err(error) => {
            let report =
                BookReport::from_error(&item.input, &item.output, &error, Some(started.elapsed()));
            BookOutcome {
                input: item.input.clone(),
                output: item.output.clone(),
                status: OutcomeStatus::Failed,
                report,
                summary: None,
                error: Some(error),
                delete_error: None,
                sources_deleted: false,
            }
        }
    }
}

fn print_outcome(
    outcome: &BookOutcome,
    options: &CommonConvertArgs,
    parallel: bool,
    emit_json_here: bool,
) {
    let quiet = options.quiet;
    let json = options.json;
    if json {
        if emit_json_here {
            emit_json(&outcome.report);
        }
        return;
    }
    if quiet {
        return;
    }
    match outcome.status {
        OutcomeStatus::Converted => {
            if parallel {
                let summary = outcome.summary.as_ref();
                if let Some(summary) = summary {
                    println!(
                        "Done: {} (pages={}, chapters={}, images={}, OCR cache={})",
                        outcome.output.display(),
                        summary.pages_processed,
                        summary.chapters,
                        summary.images,
                        if summary.cache_hit { "hit" } else { "miss" }
                    );
                }
            }
        }
        OutcomeStatus::Skipped => {
            println!(
                "Skipped (exists): {} -> {}",
                outcome.input.display(),
                outcome.output.display()
            );
        }
        OutcomeStatus::Failed => {}
    }
    if let Some(error) = &outcome.error {
        if parallel || !options.quiet {
            eprintln!("Failed '{}': {}", outcome.input.display(), error.message);
        }
    }
}

fn outcome_failures(outcomes: &[BookOutcome]) -> Vec<(PathBuf, BaegunError)> {
    outcomes
        .iter()
        .filter_map(|outcome| {
            outcome
                .error
                .as_ref()
                .map(|error| (outcome.input.clone(), error.clone()))
        })
        .collect()
}

fn outcome_delete_failures(outcomes: &[BookOutcome]) -> Vec<(PathBuf, BaegunError)> {
    outcomes
        .iter()
        .filter_map(|outcome| {
            outcome
                .delete_error
                .as_ref()
                .map(|error| (outcome.input.clone(), error.clone()))
        })
        .collect()
}

fn aggregate_outcomes(outcomes: &[BookOutcome], dry_run: bool, total: usize) -> SummaryReport {
    let mut summary = SummaryReport::new(dry_run, total);
    for outcome in outcomes {
        if let Some(conversion) = &outcome.summary {
            summary.pages_processed += conversion.pages_processed;
            summary.chapters += conversion.chapters;
            summary.images += conversion.images;
            if conversion.cache_hit {
                summary.cache_hits += 1;
            }
        }
        if outcome.sources_deleted {
            summary.source_deleted += 1;
        }
    }
    summary
}

fn print_human_batch_summary(
    summary: &SummaryReport,
    failures: &[(PathBuf, BaegunError)],
    delete_failures: &[(PathBuf, BaegunError)],
    print_failure_list: bool,
) {
    println!();
    let mut headline = format!(
        "Batch complete: {} succeeded, {} failed.",
        summary.converted, summary.failed
    );
    if summary.skipped > 0 {
        headline = format!(
            "Batch complete: {} succeeded, {} failed, {} skipped.",
            summary.converted, summary.failed, summary.skipped
        );
    }
    println!("{headline}");
    if summary.converted > 0 {
        println!(
            "Totals: {} pages, {} chapters, {} images, {} PDF OCR cache hit(s).",
            summary.pages_processed, summary.chapters, summary.images, summary.cache_hits
        );
    }
    if summary.source_deleted > 0 {
        println!("Deleted {} source file(s).", summary.source_deleted);
    }
    if !delete_failures.is_empty() {
        println!();
        println!("Source deletion failures:");
        for (path, error) in delete_failures {
            println!("  {}: {}", path.display(), error.message);
        }
    }
    if print_failure_list && !failures.is_empty() {
        println!();
        println!("Failures:");
        for (path, error) in failures {
            println!("  {}: {}", path.display(), error.message);
        }
    }
}

fn run_cache(args: CacheArgs) -> Result<(), BaegunError> {
    match args.command.unwrap_or(CacheCommand::Stats) {
        CacheCommand::Stats => {
            let stats = cache_stats(&args.cache_dir);
            println!("Cache directory: {}", args.cache_dir.display());
            if stats.entries == 0 {
                println!("Entries: 0");
            } else {
                println!(
                    "Entries: {} ({} OCR, {} metadata)",
                    stats.entries, stats.ocr_entries, stats.metadata_entries
                );
            }
            match stats.limit_bytes {
                Some(limit) => println!(
                    "Size: {} of {} limit",
                    format_bytes(stats.total_bytes),
                    format_bytes(limit)
                ),
                None => println!(
                    "Size: {} (no limit; set BAEGUN_CACHE_MAX_BYTES to cap it)",
                    format_bytes(stats.total_bytes)
                ),
            }
            Ok(())
        }
        CacheCommand::List => {
            let entries = list_cache_entries(&args.cache_dir)?;
            if entries.is_empty() {
                println!("Cache is empty: {}", args.cache_dir.display());
                return Ok(());
            }
            println!("SIZE\tMODIFIED\tKIND\tFILE");
            for entry in entries {
                println!(
                    "{}\t{}\t{}\t{}",
                    format_bytes(entry.size_bytes),
                    entry.modified.as_deref().unwrap_or("-"),
                    entry.kind.label(),
                    entry.file_name
                );
            }
            Ok(())
        }
        CacheCommand::Clear => {
            let summary = clear_cache(&args.cache_dir)?;
            if summary.removed_files == 0 {
                println!("Cache was already empty: {}", args.cache_dir.display());
            } else {
                println!(
                    "Removed {} cache file(s), freed {}.",
                    summary.removed_files,
                    format_bytes(summary.freed_bytes)
                );
            }
            Ok(())
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn build_config(
    input_pdf: PathBuf,
    output_epub: PathBuf,
    options: &CommonConvertArgs,
    api_key: Option<String>,
    table_format: TableFormat,
    pages: Option<String>,
) -> ConvertConfig {
    ConvertConfig {
        input_pdf,
        output_epub,
        api_key,
        provider: options.provider,
        model: options.model.clone(),
        pages,
        title: options.title.clone(),
        author: options.author.clone(),
        language: options.language.clone().unwrap_or_default(),
        publisher: options.publisher.clone(),
        table_format,
        extract_header: options.extract_header,
        extract_footer: options.extract_footer,
        include_images: options.include_images,
        comic_mode: options.comic,
        cache_dir: options.cache_dir.clone(),
        no_cache: options.no_cache,
        validate: options.validate,
        epubcheck_bin: options.epubcheck_bin.clone(),
        epubcheck_timeout_secs: options.epubcheck_timeout_secs,
        keep_remote_file: options.keep_remote_file,
        fail_on_warn: options.fail_on_warn,
        debug_dir: options.debug_dir.clone(),
        quiet: options.quiet || options.json,
        verbose: options.verbose,
    }
}

fn resolve_page_selection(options: &CommonConvertArgs) -> Result<Option<String>, BaegunError> {
    resolve_pages(options.preview, options.pages.as_deref())
}

fn resolve_pages(preview: bool, pages: Option<&str>) -> Result<Option<String>, BaegunError> {
    if preview {
        if pages.is_some_and(|value| !value.trim().is_empty()) {
            return Err(BaegunError::bad_args(
                "--preview selects the first 10 pages and cannot be combined with --pages. Use one of them.",
            ));
        }
        return Ok(Some(String::from("1-10")));
    }
    match pages {
        Some(spec) => PageSelection::parse(spec)
            .map(|selection| Some(selection.canonical()))
            .map_err(BaegunError::bad_args),
        None => Ok(None),
    }
}

fn estimate_input(
    input: &Path,
    pages: Option<&str>,
    provider: OcrBackend,
) -> Result<(), BaegunError> {
    let format = detect_source_format(input)?;
    match format {
        SourceFormat::Cbz => {
            println!(
                "{}: CBZ archives are converted locally; no OCR cost.",
                input.display()
            );
            Ok(())
        }
        SourceFormat::Pdf => {
            let pdf_bytes = fs::read(input).map_err(|error| {
                BaegunError::internal(format!(
                    "Failed reading input PDF '{}': {error}",
                    input.display()
                ))
            })?;
            let page_count = estimate_pdf_page_count(&pdf_bytes);
            let selection = pages
                .map(PageSelection::parse)
                .transpose()
                .map_err(BaegunError::bad_args)?;

            println!("Input: {}", input.display());
            match page_count {
                Some(total) => println!("Estimated pages: {total}"),
                None => println!("Estimated pages: unknown (could not read the PDF page tree)"),
            }
            let pages_to_ocr = match (page_count, &selection) {
                (Some(total), Some(selection)) => Some(selection.intersect_count(total)),
                (Some(total), None) => Some(total),
                (None, Some(selection)) => Some(selection.selected_page_count()),
                (None, None) => None,
            };
            if let Some(selected) = selection.as_ref() {
                println!("Selected pages: {}", selected.canonical());
            }
            if let Some(count) = pages_to_ocr {
                println!("Pages to OCR: {count}");
                if provider == OcrBackend::Mistral {
                    println!(
                        "Estimated OCR cost: about ${:.3} at the December 2026 price of ${:.2} per 1,000 pages (see {} for current pricing)",
                        estimate_ocr_cost_usd(count),
                        DECEMBER_2026_OCR_USD_PER_1000_PAGES,
                        OCR_PRICING_URL
                    );
                } else {
                    println!(
                        "Estimated OCR cost: not available for {}; its pricing depends on the selected tier.",
                        provider.display_name()
                    );
                }
            } else {
                println!(
                    "Estimated OCR cost: unknown without a page count; use --pages 1-10 to try a small selection."
                );
            }
            println!("Tip: use --pages 1-10 (or --preview) to try the first 10 pages first.");
            Ok(())
        }
    }
}

fn resolve_api_key(arg_value: Option<String>, provider: OcrBackend) -> Option<String> {
    arg_value
        .or_else(|| env::var(provider.api_key_env()).ok())
        .filter(|value| !value.trim().is_empty())
}

fn delete_source_file(
    path: &Path,
    allowed_root: Option<&Path>,
    quiet: bool,
) -> Result<(), BaegunError> {
    if let Some(root) = allowed_root {
        let canonical = fs::canonicalize(path).map_err(|error| {
            BaegunError::internal(format!(
                "Failed to resolve source file '{}' before deletion: {error}",
                path.display()
            ))
        })?;
        if !canonical.starts_with(root) {
            return Err(BaegunError::internal(format!(
                "Refusing to delete source file '{}' because it is outside the input directory '{}'",
                path.display(),
                root.display()
            )));
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        BaegunError::internal(format!(
            "Failed to inspect source file '{}' before deletion: {error}",
            path.display()
        ))
    })?;
    let file_type = metadata.file_type();
    let allowed_symlink = allowed_root.is_none() && file_type.is_symlink();
    if !file_type.is_file() && !allowed_symlink {
        return Err(BaegunError::internal(format!(
            "Refusing to delete '{}' because it is not a regular file",
            path.display()
        )));
    }
    fs::remove_file(path).map_err(|error| {
        BaegunError::internal(format!(
            "Failed to delete source file '{}': {error}",
            path.display()
        ))
    })?;
    if !quiet {
        println!("Deleted source: {}", path.display());
    }
    Ok(())
}

fn run_single_conversion(cfg: &ConvertConfig) -> Result<SingleOutcome, BaegunError> {
    if cfg.verbose {
        print_verbose_config(cfg);
    }
    if !cfg.quiet {
        println!("Converting '{}' ...", cfg.input_pdf.display());
    }

    let source_format = detect_source_format(&cfg.input_pdf)?;
    let started = Instant::now();
    let summary = convert_to_epub_with_progress(cfg, |progress| {
        if cfg.verbose {
            eprintln!(
                "baegun: {}: stage {}/{} ({}) {}",
                cfg.input_pdf.display(),
                progress.step,
                progress.total_steps,
                stage_name(progress.stage),
                progress.message
            );
        }
    })?;
    let elapsed = started.elapsed();

    if !cfg.quiet {
        println!("Done: {}", summary.output_path.display());
        match source_format {
            SourceFormat::Pdf => println!(
                "Pages: {}, chapters: {}, images: {}, OCR cache: {}",
                summary.pages_processed,
                summary.chapters,
                summary.images,
                if summary.cache_hit { "hit" } else { "miss" }
            ),
            SourceFormat::Cbz => println!(
                "Pages: {}, fixed-layout pages: {}, images: {}",
                summary.pages_processed, summary.chapters, summary.images
            ),
        }
        if let Some(validation) = summary.validation.as_ref() {
            println!(
                "Validation: passed={}, warnings={}, errors={}",
                validation.passed, validation.warnings, validation.errors
            );
        }
        for warning in &summary.warnings {
            eprintln!("Warning: {warning}");
        }
    }
    if cfg.verbose {
        eprintln!(
            "baegun: {}: finished in {:.3}s",
            cfg.input_pdf.display(),
            elapsed.as_secs_f64()
        );
    }

    Ok(SingleOutcome {
        format: source_format,
        summary,
        elapsed,
    })
}

fn print_verbose_config(cfg: &ConvertConfig) {
    eprintln!(
        "baegun: input={} output={}",
        cfg.input_pdf.display(),
        cfg.output_epub.display()
    );
    eprintln!(
        "baegun: model={} table_format={} extract_header={} extract_footer={} include_images={} comic_mode={}",
        cfg.model,
        cfg.table_format.as_str(),
        cfg.extract_header,
        cfg.extract_footer,
        cfg.include_images,
        cfg.comic_mode
    );
    eprintln!(
        "baegun: cache_dir={} no_cache={} api_key={} validate={} epubcheck_bin={} keep_remote_file={} debug_dir={}",
        cfg.cache_dir.display(),
        cfg.no_cache,
        if cfg.api_key.is_some() { "set" } else { "not set" },
        cfg.validate,
        cfg.epubcheck_bin,
        cfg.keep_remote_file,
        cfg.debug_dir
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "none".to_string())
    );
}

fn stage_name(stage: ConvertStage) -> &'static str {
    match stage {
        ConvertStage::ReadingInput => "read",
        ConvertStage::Ocr => "ocr",
        ConvertStage::Normalize => "normalize",
        ConvertStage::PackageEpub => "package",
        ConvertStage::Validate => "validate",
        ConvertStage::Complete => "complete",
    }
}

fn collect_book_files(input_dir: &Path, recursive: bool) -> Result<ScanOutcome, BaegunError> {
    let root = fs::canonicalize(input_dir).map_err(|error| {
        BaegunError::bad_args(format!(
            "Failed resolving input directory '{}': {error}",
            input_dir.display()
        ))
    })?;
    let mut outcome = ScanOutcome {
        root: root.clone(),
        files: Vec::new(),
        skipped_symlinks: Vec::new(),
        warnings: Vec::new(),
    };
    collect_book_files_inner(input_dir, &root, recursive, &mut outcome)?;
    outcome.files.sort();
    Ok(outcome)
}

fn collect_book_files_inner(
    directory: &Path,
    root: &Path,
    recursive: bool,
    outcome: &mut ScanOutcome,
) -> Result<(), BaegunError> {
    let entries = fs::read_dir(directory).map_err(|error| {
        BaegunError::internal(format!(
            "Failed reading directory '{}': {error}",
            directory.display()
        ))
    })?;

    for entry_result in entries {
        let entry = entry_result.map_err(|error| {
            BaegunError::internal(format!(
                "Failed reading directory entry in '{}': {error}",
                directory.display()
            ))
        })?;
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                outcome.warnings.push(format!(
                    "Skipping '{}': failed reading file type: {error}",
                    path.display()
                ));
                continue;
            }
        };

        if file_type.is_symlink() {
            outcome.skipped_symlinks.push(path);
            continue;
        }

        if file_type.is_dir() {
            if recursive {
                if let Err(error) = collect_book_files_inner(&path, root, true, outcome) {
                    outcome.warnings.push(format!(
                        "Skipping directory '{}': {}",
                        path.display(),
                        error.message
                    ));
                }
            }
            continue;
        }

        if !file_type.is_file() || !is_book_file(&path) {
            continue;
        }

        match fs::canonicalize(&path) {
            Ok(canonical) if canonical.starts_with(root) => outcome.files.push(path),
            Ok(_) => outcome.warnings.push(format!(
                "Skipping '{}' because it resolves outside the input directory",
                path.display()
            )),
            Err(error) => outcome.warnings.push(format!(
                "Skipping '{}': failed resolving path: {error}",
                path.display()
            )),
        }
    }

    Ok(())
}

fn report_scan_diagnostics(scan: &ScanOutcome, options: &CommonConvertArgs) {
    for warning in &scan.warnings {
        eprintln!("Warning: {warning}");
    }
    if !scan.skipped_symlinks.is_empty() {
        eprintln!(
            "Warning: skipped {} symbolic link(s) while scanning '{}'.",
            scan.skipped_symlinks.len(),
            scan.root.display()
        );
        if options.verbose {
            for path in &scan.skipped_symlinks {
                eprintln!("baegun: skipped symbolic link {}", path.display());
            }
        }
    }
}

fn is_book_file(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| value.eq_ignore_ascii_case("pdf") || value.eq_ignore_ascii_case("cbz"))
        .unwrap_or(false)
}

fn default_single_output_path(input: &Path) -> PathBuf {
    let file_name = fit_file_stem_with_suffix(
        input.file_stem().unwrap_or_else(|| OsStr::new("output")),
        EPUB_SUFFIX,
    );
    match input
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

fn derive_batch_output_path(input_pdf: &Path, input_dir: &Path, output_dir: &Path) -> PathBuf {
    let relative_path = input_pdf.strip_prefix(input_dir).ok().unwrap_or(input_pdf);
    let file_name = fit_file_stem_with_suffix(
        input_pdf
            .file_stem()
            .unwrap_or_else(|| OsStr::new("output")),
        EPUB_SUFFIX,
    );
    match relative_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => output_dir.join(parent).join(file_name),
        None => output_dir.join(file_name),
    }
}

fn unique_batch_output_path(candidate: PathBuf, used: &mut HashSet<String>) -> PathBuf {
    if used.insert(case_insensitive_path_key(&candidate)) {
        return candidate;
    }

    let parent = candidate.parent().unwrap_or_else(|| Path::new(""));
    let stem = candidate
        .file_stem()
        .unwrap_or_else(|| OsStr::new("output"));
    let mut counter = 2_usize;
    loop {
        let suffix = format!("-{counter}{EPUB_SUFFIX}");
        let suffixed = parent.join(fit_file_stem_with_suffix(stem, &suffix));
        if used.insert(case_insensitive_path_key(&suffixed)) {
            return suffixed;
        }
        counter += 1;
    }
}

fn fit_file_stem_with_suffix(stem: &OsStr, suffix: &str) -> OsString {
    let suffix_units = suffix.len();
    if os_str_units(stem).saturating_add(suffix_units) <= MAX_FILE_NAME_UNITS {
        let mut name = stem.to_os_string();
        name.push(suffix);
        return name;
    }

    let budget = MAX_FILE_NAME_UNITS.saturating_sub(suffix_units).max(1);
    let mut name = truncate_os_str(stem, budget);
    name.push(suffix);
    name
}

#[cfg(unix)]
fn os_str_units(value: &OsStr) -> usize {
    use std::os::unix::ffi::OsStrExt;
    value.as_bytes().len()
}

#[cfg(unix)]
fn truncate_os_str(value: &OsStr, max_units: usize) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = value.as_bytes();
    if bytes.len() <= max_units {
        return value.to_os_string();
    }
    let end = if let Some(text) = value.to_str() {
        let mut end = max_units;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        end
    } else {
        max_units
    };
    OsString::from_vec(bytes[..end].to_vec())
}

#[cfg(windows)]
fn os_str_units(value: &OsStr) -> usize {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().count()
}

#[cfg(windows)]
fn truncate_os_str(value: &OsStr, max_units: usize) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = value.encode_wide().collect();
    if wide.len() <= max_units {
        return value.to_os_string();
    }
    let mut end = max_units;
    if end > 0 && (0xD800..=0xDBFF).contains(&wide[end - 1]) {
        end -= 1;
    }
    OsString::from_wide(&wide[..end])
}

#[cfg(not(any(unix, windows)))]
fn os_str_units(value: &OsStr) -> usize {
    value.to_string_lossy().chars().count()
}

#[cfg(not(any(unix, windows)))]
fn truncate_os_str(value: &OsStr, max_units: usize) -> OsString {
    OsString::from(
        value
            .to_string_lossy()
            .chars()
            .take(max_units)
            .collect::<String>(),
    )
}

fn case_insensitive_path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn build_batch_failure_error(successes: usize, failures: &[(PathBuf, BaegunError)]) -> BaegunError {
    let kind = failures
        .first()
        .map(|(_, error)| error.kind)
        .unwrap_or(ErrorKind::Internal);

    let message = format!(
        "Batch conversion completed with {} failure(s) and {} success(es).",
        failures.len(),
        successes
    );

    BaegunError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::{
        default_single_output_path, derive_batch_output_path, is_book_file, os_str_units,
        resolve_pages, unique_batch_output_path, Cli, Commands,
    };
    use clap::Parser;
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn default_on_toggles_accept_explicit_boolean_values() {
        let cli = Cli::try_parse_from([
            "baegun",
            "convert",
            "in.pdf",
            "--include-images",
            "false",
            "--extract-header",
            "false",
            "--extract-footer",
            "true",
        ])
        .expect("documented boolean syntax should parse");

        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        assert!(!args.options.include_images);
        assert!(!args.options.extract_header);
        assert!(args.options.extract_footer);
    }

    #[test]
    fn default_on_toggles_default_to_true() {
        let cli = Cli::try_parse_from(["baegun", "convert", "in.pdf"])
            .expect("plain convert invocation should parse");

        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        assert!(args.options.include_images);
        assert!(args.options.extract_header);
        assert!(args.options.extract_footer);
    }

    #[test]
    fn epubcheck_timeout_defaults_and_rejects_zero() {
        let cli = Cli::try_parse_from(["baegun", "convert", "in.pdf"])
            .expect("plain convert invocation should parse");
        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        assert_eq!(args.options.epubcheck_timeout_secs, 120);
        super::validate_epubcheck_timeout(&args.options).expect("default timeout should be valid");

        let cli = Cli::try_parse_from(["baegun", "convert", "in.pdf", "--epubcheck-timeout", "0"])
            .expect("zero timeout should parse for explicit validation");
        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        let error = super::validate_epubcheck_timeout(&args.options)
            .expect_err("zero timeout must be rejected");
        assert_eq!(error.kind, baegun_core::ErrorKind::BadArgs);
    }

    #[test]
    fn language_option_is_optional_and_honors_explicit_english() {
        let cli = Cli::try_parse_from(["baegun", "convert", "in.pdf"])
            .expect("plain convert invocation should parse");
        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        assert_eq!(args.options.language, None);

        let cli = Cli::try_parse_from(["baegun", "convert", "in.pdf", "--language", "en"])
            .expect("explicit language should parse");
        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        assert_eq!(args.options.language.as_deref(), Some("en"));
    }

    #[test]
    fn preview_and_page_selection_are_normalized_or_rejected() {
        assert_eq!(resolve_pages(true, None).unwrap(), Some("1-10".to_string()));
        assert_eq!(
            resolve_pages(false, Some(" 3, 1-2 ")).unwrap(),
            Some("1-3".to_string())
        );
        assert!(resolve_pages(true, Some("1-5")).is_err());
        assert!(resolve_pages(false, Some("0-5")).is_err());
    }

    #[test]
    fn cli_accepts_page_range_preview_and_estimate() {
        let cli = Cli::try_parse_from([
            "baegun",
            "convert",
            "in.pdf",
            "--pages",
            "2-4",
            "--estimate",
        ])
        .expect("documented page options should parse");
        let Commands::Convert(args) = cli.command else {
            panic!("expected convert subcommand");
        };
        assert_eq!(args.options.pages.as_deref(), Some("2-4"));
        assert!(args.options.estimate);
        assert!(!args.options.preview);
    }

    #[test]
    fn book_detection_is_case_insensitive() {
        assert!(is_book_file(Path::new("sample.pdf")));
        assert!(is_book_file(Path::new("sample.PDF")));
        assert!(is_book_file(Path::new("sample.cbz")));
        assert!(is_book_file(Path::new("sample.CBZ")));
        assert!(!is_book_file(Path::new("sample.txt")));
    }

    #[test]
    fn batch_output_preserves_relative_path_structure() {
        let input_dir = PathBuf::from("input");
        let output_dir = PathBuf::from("output");
        let input_pdf = input_dir.join("nested").join("book.pdf");

        let output = derive_batch_output_path(&input_pdf, &input_dir, &output_dir);
        assert_eq!(output, output_dir.join("nested").join("book.epub"));
    }

    #[test]
    fn batch_output_suffixes_case_insensitive_pdf_cbz_name_collisions() {
        let mut used = HashSet::new();
        let input_dir = PathBuf::from("input");
        let output_dir = PathBuf::from("output");
        let pdf = derive_batch_output_path(&input_dir.join("Book.pdf"), &input_dir, &output_dir);
        let cbz = derive_batch_output_path(&input_dir.join("book.cbz"), &input_dir, &output_dir);
        let first = unique_batch_output_path(pdf, &mut used);
        let second = unique_batch_output_path(cbz, &mut used);
        assert_eq!(first, PathBuf::from("output/Book.epub"));
        assert_eq!(second, PathBuf::from("output/book-2.epub"));
    }

    fn temp_workspace(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("baegun-cli-{name}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&root).expect("temp workspace should be created");
        root
    }

    #[test]
    fn long_input_names_still_create_writable_output_names() {
        let root = temp_workspace("long-names");
        let input_dir = root.join("input");
        let output_dir = root.join("output");
        fs::create_dir_all(&input_dir).expect("input dir should exist");
        fs::create_dir_all(&output_dir).expect("output dir should exist");
        let stem = "a".repeat(251);
        let input = input_dir.join(format!("{stem}.cbz"));
        let mut used = HashSet::new();

        let first = unique_batch_output_path(
            derive_batch_output_path(&input, &input_dir, &output_dir),
            &mut used,
        );
        let first_name = first
            .file_name()
            .and_then(|name| name.to_str())
            .expect("output name should be UTF-8")
            .to_string();
        assert!(first_name.ends_with(".epub"));
        assert!(os_str_units(first.file_name().expect("file name")) <= 255);
        fs::write(&first, b"x").expect("long output name should be writable");

        let second = unique_batch_output_path(
            derive_batch_output_path(&input, &input_dir, &output_dir),
            &mut used,
        );
        let second_name = second
            .file_name()
            .and_then(|name| name.to_str())
            .expect("collision output name should be UTF-8")
            .to_string();
        assert_ne!(first_name, second_name);
        assert!(second_name.ends_with(".epub"));
        assert!(os_str_units(second.file_name().expect("file name")) <= 255);
        fs::write(&second, b"y").expect("collision output name should be writable");

        let single = default_single_output_path(&input);
        assert!(os_str_units(single.file_name().expect("file name")) <= 255);
        assert!(single.to_str().is_some());
        fs::write(&single, b"z").expect("single output name should be writable");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn long_unicode_names_truncate_without_splitting_characters() {
        let root = temp_workspace("unicode-long");
        let input_dir = root.join("input");
        let input = input_dir.join(format!("{}.pdf", "ü".repeat(251)));
        let output = derive_batch_output_path(&input, &input_dir, &root.join("out"));
        let name = output
            .file_name()
            .expect("output should have a file name")
            .to_str()
            .expect("truncated output name should stay valid UTF-8");
        assert!(name.ends_with(".epub"));
        assert!(!name.contains('\u{fffd}'));
        assert!(os_str_units(output.file_name().expect("file name")) <= 255);

        let _ = fs::remove_dir_all(root);
    }
}
