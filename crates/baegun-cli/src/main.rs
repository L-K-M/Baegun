use baegun_core::{
    cache_stats, clear_cache, convert_to_epub, detect_source_format, estimate_ocr_cost_usd,
    estimate_pdf_page_count, list_cache_entries, BaegunError, ConvertConfig, ConvertSummary,
    ErrorKind, PageSelection, SourceFormat, TableFormat, DECEMBER_2026_OCR_USD_PER_1000_PAGES,
    OCR_PRICING_URL,
};
use clap::{ArgAction, Args, Parser, Subcommand};
use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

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

fn run_convert(args: ConvertArgs) -> Result<(), BaegunError> {
    validate_epubcheck_timeout(&args.options)?;
    let output_epub = args
        .output
        .unwrap_or_else(|| default_single_output_path(&args.input));

    let api_key = resolve_api_key(args.options.api_key.clone());

    let table_format = args
        .options
        .table_format
        .parse::<TableFormat>()
        .map_err(BaegunError::bad_args)?;
    let pages = resolve_page_selection(&args.options)?;
    if args.options.estimate {
        return estimate_input(&args.input, pages.as_deref());
    }

    let delete_source = args.options.delete_source;
    let input_path = args.input.clone();
    let cfg = build_config(
        args.input,
        output_epub,
        &args.options,
        api_key,
        table_format,
        pages,
    );
    run_single_conversion(&cfg)?;

    if delete_source {
        delete_source_file(&input_path, cfg.quiet)?;
    }

    Ok(())
}

fn run_convert_batch(args: ConvertBatchArgs) -> Result<(), BaegunError> {
    validate_epubcheck_timeout(&args.options)?;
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
    fs::create_dir_all(&output_dir).map_err(|error| {
        BaegunError::internal(format!(
            "Failed creating output directory '{}': {error}",
            output_dir.display()
        ))
    })?;

    let api_key = resolve_api_key(args.options.api_key.clone());

    let table_format = args
        .options
        .table_format
        .parse::<TableFormat>()
        .map_err(BaegunError::bad_args)?;
    let pages = resolve_page_selection(&args.options)?;

    let book_files = collect_book_files(&args.input_dir, args.recursive)?;
    if book_files.is_empty() {
        return Err(BaegunError::bad_args(format!(
            "No PDF or CBZ files found in '{}'.",
            args.input_dir.display()
        )));
    }
    if args.options.estimate {
        for input in &book_files {
            estimate_input(input, pages.as_deref())?;
        }
        return Ok(());
    }

    if !args.options.quiet {
        println!(
            "Found {} book file(s) in '{}'{}.",
            book_files.len(),
            args.input_dir.display(),
            if args.recursive { " (recursive)" } else { "" }
        );
    }

    let mut successes = 0_usize;
    let mut failures: Vec<(PathBuf, BaegunError)> = Vec::new();
    let mut total_pages = 0_usize;
    let mut total_chapters = 0_usize;
    let mut total_images = 0_usize;
    let mut cache_hits = 0_usize;
    let mut sources_deleted = 0_usize;
    let mut used_outputs = HashSet::new();

    for input in book_files {
        let output_epub = unique_batch_output_path(
            derive_batch_output_path(&input, &args.input_dir, &output_dir),
            &mut used_outputs,
        );
        if let Some(parent) = output_epub.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                BaegunError::internal(format!(
                    "Failed creating output directory '{}': {error}",
                    parent.display()
                ))
            })?;
        }

        let cfg = build_config(
            input.clone(),
            output_epub,
            &args.options,
            api_key.clone(),
            table_format,
            pages.clone(),
        );

        match run_single_conversion(&cfg) {
            Ok(summary) => {
                successes += 1;
                total_pages += summary.pages_processed;
                total_chapters += summary.chapters;
                total_images += summary.images;
                if summary.cache_hit {
                    cache_hits += 1;
                }
                if args.options.delete_source {
                    if let Err(error) = delete_source_file(&input, args.options.quiet) {
                        if !args.options.quiet {
                            eprintln!(
                                "Warning: converted '{}' but failed to delete source: {}",
                                input.display(),
                                error.message
                            );
                        }
                    } else {
                        sources_deleted += 1;
                    }
                }
            }
            Err(error) => {
                if !args.options.quiet {
                    eprintln!("Failed '{}': {}", input.display(), error.message);
                }
                failures.push((input, error));
            }
        }
    }

    if !args.options.quiet {
        println!();
        println!(
            "Batch complete: {} succeeded, {} failed.",
            successes,
            failures.len()
        );
        if successes > 0 {
            println!(
                "Totals: {} pages, {} chapters, {} images, {} PDF OCR cache hit(s).",
                total_pages, total_chapters, total_images, cache_hits
            );
        }
        if sources_deleted > 0 {
            println!("Deleted {} source file(s).", sources_deleted);
        }
        if !failures.is_empty() {
            println!();
            println!("Failures:");
            for (path, error) in &failures {
                println!("  {}: {}", path.display(), error.message);
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(build_batch_failure_error(successes, &failures))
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
        quiet: options.quiet,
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

fn estimate_input(input: &Path, pages: Option<&str>) -> Result<(), BaegunError> {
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
                println!(
                    "Estimated OCR cost: about ${:.3} at the December 2026 price of ${:.2} per 1,000 pages (see {} for current pricing)",
                    estimate_ocr_cost_usd(count),
                    DECEMBER_2026_OCR_USD_PER_1000_PAGES,
                    OCR_PRICING_URL
                );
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

fn resolve_api_key(arg_value: Option<String>) -> Option<String> {
    arg_value
        .or_else(|| env::var("MISTRAL_API_KEY").ok())
        .filter(|value| !value.trim().is_empty())
}

fn delete_source_file(path: &Path, quiet: bool) -> Result<(), BaegunError> {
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

fn run_single_conversion(cfg: &ConvertConfig) -> Result<ConvertSummary, BaegunError> {
    if !cfg.quiet {
        println!("Converting '{}' ...", cfg.input_pdf.display());
    }

    let source_format = detect_source_format(&cfg.input_pdf)?;
    let summary = convert_to_epub(cfg)?;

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

    Ok(summary)
}

fn collect_book_files(input_dir: &Path, recursive: bool) -> Result<Vec<PathBuf>, BaegunError> {
    let mut files = Vec::new();
    collect_book_files_inner(input_dir, recursive, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_book_files_inner(
    directory: &Path,
    recursive: bool,
    files: &mut Vec<PathBuf>,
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

        if path.is_dir() {
            if recursive {
                collect_book_files_inner(&path, true, files)?;
            }
            continue;
        }

        if is_book_file(&path) {
            files.push(path);
        }
    }

    Ok(())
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
