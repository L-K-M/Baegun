use baegun_core::{
    convert_to_epub_with_progress_and_cancel, estimate_ocr_cost_usd, estimate_pdf_page_count,
    CancelToken, ConvertConfig, ConvertProgress, ConvertStage, ErrorKind, OcrBackend, TableFormat,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};
use tauri::{Emitter, Manager};

const CONVERT_PROGRESS_EVENT: &str = "baegun://convert-progress";
const MAX_FOLDER_DEPTH: usize = 16;
const MAX_FOLDER_ENTRIES: usize = 20_000;
const MAX_FOLDER_BOOKS: usize = 2_000;

#[derive(Default)]
pub struct ConversionControl {
    current: std::sync::Mutex<Option<CancelToken>>,
}

#[derive(Debug, Deserialize)]
pub struct ConvertRequest {
    pub input_path: String,
    pub output_path: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub pages: Option<String>,
    pub preview: Option<bool>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub table_format: Option<String>,
    pub extract_header: Option<bool>,
    pub extract_footer: Option<bool>,
    pub include_images: Option<bool>,
    pub comic_mode: Option<bool>,
    pub no_cache: Option<bool>,
    pub validate: Option<bool>,
    pub fail_on_warn: Option<bool>,
    pub quiet: Option<bool>,
    pub verbose: Option<bool>,
    pub cache_only: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ConvertResponse {
    pub output_path: String,
    pub pages_processed: usize,
    pub chapters: usize,
    pub images: usize,
    pub cache_hit: bool,
    pub warnings: Vec<String>,
    pub validation_warnings: usize,
    pub validation_errors: usize,
    pub title: String,
    pub author: Option<String>,
    pub language: String,
    pub publisher: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ApiKeyStatus {
    pub stored: bool,
    pub environment: bool,
    pub configured: bool,
}

#[derive(Debug, Serialize)]
pub struct InputEstimate {
    pub path: String,
    pub kind: String,
    pub pages: Option<usize>,
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConvertProgressEvent {
    pub input_path: String,
    pub output_path: String,
    pub stage: ConvertStage,
    pub step: usize,
    pub total_steps: usize,
    pub message: String,
    pub cache_hit: Option<bool>,
}

#[tauri::command]
pub async fn convert_book(
    app: tauri::AppHandle,
    request: ConvertRequest,
) -> Result<ConvertResponse, String> {
    let (input_path, output_path) = crate::ipc_policy::validate_conversion_paths(
        &PathBuf::from(&request.input_path),
        request.output_path.as_deref().map(Path::new),
    )?;

    let cache_only = request.cache_only.unwrap_or(false);
    let api_key = if cache_only {
        None
    } else {
        resolve_api_key(&app, request.api_key.clone())
    };

    let cache_dir = app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("Failed resolving app cache directory: {error}"))?;

    let epubcheck_bin = resolve_epubcheck_bin(&app);
    let pages = if request.preview.unwrap_or(false) {
        if request
            .pages
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return Err(
                "Preview and an explicit page selection cannot be combined. Use one of them."
                    .to_string(),
            );
        }
        Some(String::from("1-10"))
    } else {
        request
            .pages
            .clone()
            .filter(|value| !value.trim().is_empty())
    };

    let cfg = build_convert_config(
        request,
        input_path,
        output_path,
        api_key,
        pages,
        cache_dir,
        epubcheck_bin,
    )?;

    let cancel = CancelToken::new();
    {
        let control = app.state::<ConversionControl>();
        let mut current = control
            .current
            .lock()
            .map_err(|_| "Conversion control lock failed.".to_string())?;
        if current.as_ref().is_some_and(|token| !token.is_cancelled()) {
            return Err("A conversion is already running.".to_string());
        }
        *current = Some(cancel.clone());
    }

    let progress_input_path = cfg.input_pdf.to_string_lossy().to_string();
    let progress_output_path = cfg.output_epub.to_string_lossy().to_string();
    let app_handle = app.clone();
    let cancel_for_task = cancel.clone();

    let join_result = tauri::async_runtime::spawn_blocking(move || {
        convert_to_epub_with_progress_and_cancel(
            &cfg,
            |progress: &ConvertProgress| {
                let event = ConvertProgressEvent {
                    input_path: progress_input_path.clone(),
                    output_path: progress_output_path.clone(),
                    stage: progress.stage,
                    step: progress.step,
                    total_steps: progress.total_steps,
                    message: progress.message.clone(),
                    cache_hit: progress.cache_hit,
                };

                let _ = app_handle.emit(CONVERT_PROGRESS_EVENT, event);
            },
            &cancel_for_task,
        )
    })
    .await;
    if let Ok(mut current) = app.state::<ConversionControl>().current.lock() {
        *current = None;
    }
    let summary = join_result
        .map_err(|error| format!("Conversion task failed to join: {error}"))?
        .map_err(|error| {
            if cache_only
                && error.kind == ErrorKind::BadArgs
                && error.message.contains("Missing API key")
            {
                String::from(
                    "The cached OCR for this book is no longer available. Convert it again with an API key.",
                )
            } else {
                error.message
            }
        })?;

    let (validation_warnings, validation_errors) = summary
        .validation
        .as_ref()
        .map(|validation| (validation.warnings, validation.errors))
        .unwrap_or((0, 0));

    Ok(ConvertResponse {
        output_path: summary.output_path.to_string_lossy().to_string(),
        pages_processed: summary.pages_processed,
        chapters: summary.chapters,
        images: summary.images,
        cache_hit: summary.cache_hit,
        warnings: summary.warnings,
        validation_warnings,
        validation_errors,
        title: summary.title,
        author: summary.author,
        language: summary.language,
        publisher: summary.publisher,
    })
}

#[tauri::command]
pub async fn convert_pdf(
    app: tauri::AppHandle,
    request: ConvertRequest,
) -> Result<ConvertResponse, String> {
    convert_book(app, request).await
}

#[tauri::command]
pub fn api_key_status(app: tauri::AppHandle) -> Result<ApiKeyStatus, String> {
    Ok(read_api_key_status(&app))
}

#[tauri::command]
pub fn store_api_key(app: tauri::AppHandle, key: String) -> Result<ApiKeyStatus, String> {
    let config_dir = app
        .path()
        .app_config_dir()
        .map_err(|error| format!("Failed resolving the app config directory: {error}"))?;
    crate::secrets::store_api_key(&config_dir, &key)?;
    Ok(read_api_key_status(&app))
}

#[tauri::command]
pub fn clear_api_key(app: tauri::AppHandle) -> Result<ApiKeyStatus, String> {
    let config_dir = app
        .path()
        .app_config_dir()
        .map_err(|error| format!("Failed resolving the app config directory: {error}"))?;
    crate::secrets::clear_api_key(&config_dir)?;
    Ok(read_api_key_status(&app))
}

fn read_api_key_status(app: &tauri::AppHandle) -> ApiKeyStatus {
    let stored = app
        .path()
        .app_config_dir()
        .ok()
        .and_then(|dir| crate::secrets::load_api_key(&dir))
        .is_some();
    let environment = environment_api_key().is_some();
    ApiKeyStatus {
        stored,
        environment,
        configured: stored || environment,
    }
}

fn resolve_api_key(app: &tauri::AppHandle, requested: Option<String>) -> Option<String> {
    requested
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            app.path()
                .app_config_dir()
                .ok()
                .and_then(|dir| crate::secrets::load_api_key(&dir))
        })
        .or_else(environment_api_key)
}

fn environment_api_key() -> Option<String> {
    env::var("MISTRAL_API_KEY")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[tauri::command]
pub async fn estimate_inputs(paths: Vec<String>) -> Result<Vec<InputEstimate>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        paths
            .into_iter()
            .map(estimate_input)
            .collect::<Result<Vec<_>, String>>()
    })
    .await
    .map_err(|error| format!("Estimate task failed to join: {error}"))?
}

fn estimate_input(path: String) -> Result<InputEstimate, String> {
    let source = PathBuf::from(&path);
    crate::ipc_policy::validate_estimate_path(&source)?;
    let extension = source
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if extension == "cbz" {
        return Ok(InputEstimate {
            path,
            kind: String::from("cbz"),
            pages: None,
            estimated_cost_usd: None,
        });
    }
    if extension != "pdf" {
        return Ok(InputEstimate {
            path,
            kind: String::from("other"),
            pages: None,
            estimated_cost_usd: None,
        });
    }
    let pages = estimate_pdf_pages(&source);
    let estimated_cost_usd = pages.map(estimate_ocr_cost_usd);
    Ok(InputEstimate {
        path,
        kind: String::from("pdf"),
        pages,
        estimated_cost_usd,
    })
}

fn estimate_pdf_pages(path: &Path) -> Option<usize> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 512 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    estimate_pdf_page_count(&bytes)
}

#[tauri::command]
pub fn cancel_conversion(app: tauri::AppHandle) -> Result<bool, String> {
    let control = app.state::<ConversionControl>();
    let current = control
        .current
        .lock()
        .map_err(|_| "Conversion control lock failed.".to_string())?;
    match current.as_ref() {
        Some(token) => {
            token.cancel();
            Ok(true)
        }
        None => Ok(false),
    }
}

#[tauri::command]
pub async fn is_directory(path: String) -> Result<bool, String> {
    Ok(PathBuf::from(path).is_dir())
}

#[tauri::command]
pub fn open_output_folder(path: String) -> Result<(), String> {
    let folder = validate_output_folder(Path::new(&path))?;
    open::that(folder)
        .map(|_| ())
        .map_err(|error| format!("Unable to open the output folder: {error}"))
}

fn validate_output_folder(path: &Path) -> Result<&Path, String> {
    if path.as_os_str().is_empty() {
        return Err(String::from("No output folder was given."));
    }

    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("Cannot open output folder '{}': {error}", path.display()))?;
    if !metadata.is_dir() {
        return Err(format!("'{}' is not a folder.", path.display()));
    }

    Ok(path)
}

#[tauri::command]
pub fn list_books(directory: String) -> Result<Vec<String>, String> {
    let root = PathBuf::from(directory);
    let metadata = std::fs::symlink_metadata(&root)
        .map_err(|error| format!("Cannot open folder '{}': {error}", root.display()))?;

    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("'{}' is not a folder.", root.display()));
    }

    list_books_in_folder(&root)
}

fn list_books_in_folder(root: &Path) -> Result<Vec<String>, String> {
    let mut books = Vec::new();
    let mut entries_seen = 0usize;
    let mut folders = vec![(root.to_path_buf(), 0usize)];

    while let Some((folder, depth)) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => {
                return Err(format!(
                    "Cannot read folder '{}': {error}",
                    folder.display()
                ));
            }
            Err(_) => continue,
        };

        for entry in entries {
            entries_seen += 1;
            if entries_seen > MAX_FOLDER_ENTRIES {
                return Err(format!(
                    "Folder has more than {MAX_FOLDER_ENTRIES} entries; add a subfolder instead."
                ));
            }

            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if name_text.starts_with('.') || name_text == "__MACOSX" {
                continue;
            }

            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }

            let path = entry.path();
            if file_type.is_dir() {
                if depth < MAX_FOLDER_DEPTH {
                    folders.push((path, depth + 1));
                }
                continue;
            }

            if !file_type.is_file() || !is_book_path(&path) {
                continue;
            }

            let Some(path_text) = path.to_str() else {
                continue;
            };
            books.push(path_text.to_owned());
            if books.len() > MAX_FOLDER_BOOKS {
                return Err(format!(
                    "Folder has more than {MAX_FOLDER_BOOKS} books; add a subfolder instead."
                ));
            }
        }
    }

    books.sort_by(|left, right| {
        left.to_lowercase()
            .cmp(&right.to_lowercase())
            .then_with(|| left.cmp(right))
    });
    Ok(books)
}

fn is_book_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("pdf") || extension.eq_ignore_ascii_case("cbz")
        })
}

#[tauri::command]
pub fn get_system_colors() -> Result<crate::system_colors::SystemColors, String> {
    Ok(crate::system_colors::get_system_colors())
}

fn build_convert_config(
    request: ConvertRequest,
    input_path: PathBuf,
    output_path: PathBuf,
    api_key: Option<String>,
    pages: Option<String>,
    cache_dir: PathBuf,
    epubcheck_bin: String,
) -> Result<ConvertConfig, String> {
    let table_format = request
        .table_format
        .as_deref()
        .unwrap_or("html")
        .parse::<TableFormat>()
        .map_err(|error| format!("Invalid table format: {error}"))?;

    let comic_mode = request.comic_mode.unwrap_or(false);

    Ok(ConvertConfig {
        input_pdf: input_path,
        output_epub: output_path,
        api_key,
        provider: OcrBackend::Mistral,
        model: request
            .model
            .unwrap_or_else(|| String::from("mistral-ocr-latest")),
        pages,
        title: request.title,
        author: request.author,
        language: request.language.unwrap_or_default(),
        publisher: request.publisher,
        table_format,
        extract_header: request.extract_header.unwrap_or(true),
        extract_footer: request.extract_footer.unwrap_or(true),
        include_images: request.include_images.unwrap_or(true) || comic_mode,
        comic_mode,
        cache_dir,
        no_cache: if request.cache_only.unwrap_or(false) {
            false
        } else {
            request.no_cache.unwrap_or(false)
        },
        validate: request.validate.unwrap_or(false),
        epubcheck_bin,
        epubcheck_timeout_secs: baegun_core::DEFAULT_EPUBCHECK_TIMEOUT_SECS,
        keep_remote_file: false,
        fail_on_warn: request.fail_on_warn.unwrap_or(false),
        debug_dir: None,
        quiet: request.quiet.unwrap_or(true),
        verbose: request.verbose.unwrap_or(false),
    })
}

fn resolve_epubcheck_bin(app: &tauri::AppHandle) -> String {
    let env_override = env::var("EPUBCHECK_BIN")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let path_var = env::var_os("PATH");
    let resource_dir = app.path().resource_dir().ok();
    resolve_epubcheck_bin_for(
        env_override.as_deref(),
        resource_dir.as_deref(),
        path_var.as_deref(),
    )
}

fn resolve_epubcheck_bin_for(
    env_override: Option<&str>,
    resource_dir: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> String {
    let command = env_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("epubcheck");

    if path_like_command(command) {
        return command.to_owned();
    }

    find_command(command, resource_dir, path_var)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| command.to_owned())
}

fn find_command(
    command: &str,
    resource_dir: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    if let Some(path_var) = path_var {
        for dir in env::split_paths(path_var) {
            push_unique_dir(&mut dirs, &mut seen, dir);
        }
    }

    if let Some(resource_dir) = resource_dir {
        push_unique_dir(&mut dirs, &mut seen, resource_dir.join("bin"));
        push_unique_dir(&mut dirs, &mut seen, resource_dir.to_path_buf());
    }

    for dir in common_executable_dirs() {
        push_unique_dir(&mut dirs, &mut seen, dir);
    }

    let names = command_names(command);
    for dir in dirs {
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn path_like_command(command: &str) -> bool {
    let path = Path::new(command);
    path.is_absolute() || path.components().count() > 1
}

fn push_unique_dir(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, dir: PathBuf) {
    if seen.insert(dir.clone()) {
        dirs.push(dir);
    }
}

fn common_executable_dirs() -> Vec<PathBuf> {
    [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
        "/usr/bin",
        "/bin",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

fn command_names(command: &str) -> Vec<String> {
    let path = Path::new(command);
    if path.extension().is_some() {
        return vec![command.to_owned()];
    }

    #[cfg(not(windows))]
    {
        vec![command.to_owned()]
    }

    #[cfg(windows)]
    {
        let mut names = vec![command.to_owned()];
        let extensions =
            env::var("PATHEXT").unwrap_or_else(|_| String::from(".COM;.EXE;.BAT;.CMD"));
        for extension in extensions.split(';') {
            let extension = extension.trim();
            if !extension.is_empty() {
                names.push(format!("{command}{extension}"));
            }
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_convert_config, list_books, list_books_in_folder, resolve_epubcheck_bin_for,
        validate_output_folder, ConvertRequest,
    };
    use sha2::{Digest, Sha256};
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn environment_override_is_used_as_a_trusted_path() {
        let resolved = resolve_epubcheck_bin_for(
            Some("  /opt/custom/epubcheck  "),
            None,
            Some(&OsString::from("/nonexistent")),
        );
        assert_eq!(resolved, "/opt/custom/epubcheck");
    }

    #[test]
    fn finds_epubcheck_on_path_and_in_resource_directory() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let fake = directory.path().join("epubcheck");
        fs::write(&fake, b"#!/bin/sh\nexit 0\n").expect("fake validator should be written");

        let path_var =
            std::env::join_paths([directory.path()]).expect("path list should be joinable");
        let from_path = resolve_epubcheck_bin_for(None, None, Some(&path_var));
        assert_eq!(PathBuf::from(from_path), fake);

        let path_var_other = std::env::join_paths([directory.path().join("empty")])
            .expect("path list should be joinable");
        let from_resources =
            resolve_epubcheck_bin_for(None, Some(directory.path()), Some(&path_var_other));
        assert_eq!(PathBuf::from(from_resources), fake);
    }

    #[test]
    fn missing_epubcheck_falls_back_to_command_name() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let empty_path =
            std::env::join_paths([directory.path()]).expect("path list should be joinable");
        let resolved = resolve_epubcheck_bin_for(None, None, Some(&empty_path));
        assert_eq!(resolved, "epubcheck");
    }

    fn cache_snapshot(directory: &Path) -> Vec<(String, Vec<u8>)> {
        let mut entries = fs::read_dir(directory)
            .expect("cache directory should be readable")
            .map(|entry| {
                let entry = entry.expect("cache entry should be readable");
                let name = entry.file_name().to_string_lossy().into_owned();
                let bytes = fs::read(entry.path()).expect("cache file should be readable");
                (name, bytes)
            })
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries
    }

    fn test_cache_key(pdf_bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(pdf_bytes);
        hasher.update(b"mistral");
        hasher.update(b"mistral-ocr-latest");
        hasher.update(b"html");
        hasher.update(b"1");
        hasher.update(b"1");
        hasher.update(b"1");
        hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
        format!("{:x}", hasher.finalize())
    }

    fn request_from_json(value: serde_json::Value) -> ConvertRequest {
        serde_json::from_value(value).expect("request JSON should deserialize")
    }

    #[test]
    fn request_with_no_cache_writes_nothing_into_cache_folder() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let root = directory.path();
        let cache_dir = root.join("cache");
        fs::create_dir_all(&cache_dir).expect("cache directory should be created");
        let input = root.join("book.pdf");
        let output = root.join("book.epub");
        let pdf_bytes = b"%PDF-1.4\n% no-cache request fixture\n";
        fs::write(&input, pdf_bytes).expect("PDF fixture should be written");

        let cache_path = cache_dir.join(format!("{}.ocr.json", test_cache_key(pdf_bytes)));
        fs::write(
            &cache_path,
            r##"{"model":"mistral-ocr-latest","pages":[{"index":0,"markdown":"# Chapter One\n\nBody text.","images":[]}]}"##,
        )
        .expect("seeded cache should be written");
        let before = cache_snapshot(&cache_dir);

        let request = request_from_json(serde_json::json!({
            "input_path": input.to_string_lossy(),
            "output_path": output.to_string_lossy(),
            "no_cache": true
        }));
        let cfg = build_convert_config(
            request,
            input.clone(),
            output.clone(),
            None,
            None,
            cache_dir.clone(),
            "epubcheck".to_string(),
        )
        .expect("request config should build");
        assert!(cfg.no_cache);

        let error = baegun_core::convert_to_epub(&cfg)
            .expect_err("no_cache must ignore the seeded cache and fail without a key");
        assert!(
            error.message.contains("Missing API key"),
            "{}",
            error.message
        );
        assert_eq!(
            cache_snapshot(&cache_dir),
            before,
            "no_cache request must not write into the cache folder"
        );
        assert!(!output.exists());

        // The seeded payload is usable when caching is enabled; this would
        // have succeeded and hidden the dropped no_cache field.
        let request = request_from_json(serde_json::json!({
            "input_path": input.to_string_lossy(),
            "output_path": output.to_string_lossy(),
            "no_cache": false
        }));
        let cfg = build_convert_config(
            request,
            input,
            output.clone(),
            None,
            None,
            cache_dir.clone(),
            "epubcheck".to_string(),
        )
        .expect("request config should build");
        let summary = baegun_core::convert_to_epub(&cfg)
            .expect("seeded cache should convert without an API key");
        assert!(summary.cache_hit);
        assert!(output.exists());
        assert_eq!(cache_snapshot(&cache_dir), before);
    }

    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_test_folder(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "baegun-output-folder-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).expect("create temporary folder");
        folder
    }

    #[test]
    fn output_folder_validation_accepts_only_folders() {
        let root = temporary_test_folder("validation");
        let file = root.join("book.epub");
        std::fs::write(&file, b"x").expect("write file");

        assert!(validate_output_folder(&root).is_ok());
        let error = validate_output_folder(&file).expect_err("file is not a folder");
        assert!(error.contains("is not a folder"));
        assert!(validate_output_folder(Path::new("")).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
    fn temporary_folder(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "baegun-list-books-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).expect("create temporary folder");
        folder
    }

    #[test]
    fn list_books_collects_supported_books_recursively_and_skips_noise() {
        let root = temporary_folder("nested");
        std::fs::create_dir_all(root.join("sub")).expect("create subfolder");
        std::fs::write(root.join("first.pdf"), b"x").expect("write pdf");
        std::fs::write(root.join("sub").join("SECOND.CBZ"), b"x").expect("write cbz");
        std::fs::write(root.join("notes.txt"), b"x").expect("write notes");
        std::fs::write(root.join(".hidden.pdf"), b"x").expect("write hidden pdf");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("first.pdf"), root.join("link.pdf"))
            .expect("create symlink");

        let books = list_books_in_folder(&root).expect("list books");
        let names: Vec<String> = books
            .iter()
            .map(|path| {
                Path::new(path)
                    .file_name()
                    .expect("file name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();

        assert_eq!(
            names,
            vec![String::from("first.pdf"), String::from("SECOND.CBZ")]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn list_books_rejects_a_file() {
        let root = temporary_folder("file");
        let file = root.join("book.pdf");
        std::fs::write(&file, b"x").expect("write file");

        let error =
            list_books(file.to_string_lossy().into_owned()).expect_err("file is not a folder");
        assert!(error.contains("is not a folder"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
