use crate::errors::{BaegunError, Result};
use crate::models::{BookMetadata, ConvertConfig, MistralOcrResponse};
use crate::pages::PageSelection;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::Builder;

/// Optional cap for the OCR and metadata cache. There is no default limit: every
/// OCR result was paid for, so removing one requires the user to configure
/// `BAEGUN_CACHE_MAX_BYTES`. Entries over the cap are removed oldest-first; the
/// entry that was just written is kept even if it alone exceeds it.
const CACHE_LIMIT_ENV: &str = "BAEGUN_CACHE_MAX_BYTES";
const OCR_SUFFIX: &str = ".ocr.json";
const METADATA_SUFFIX: &str = ".metadata.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheEntryKind {
    Ocr,
    Metadata,
}

impl CacheEntryKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ocr => "ocr",
            Self::Metadata => "metadata",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CacheEntryInfo {
    pub file_name: String,
    pub kind: CacheEntryKind,
    pub size_bytes: u64,
    pub modified: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub ocr_entries: usize,
    pub metadata_entries: usize,
    pub total_bytes: u64,
    pub limit_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheStoreOutcome {
    pub evicted: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct CacheClearSummary {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

struct CacheFile {
    path: PathBuf,
    kind: CacheEntryKind,
    size_bytes: u64,
    modified: SystemTime,
}

pub fn compute_cache_key(cfg: &ConvertConfig, pdf_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pdf_bytes);
    hasher.update(cfg.provider.as_str().as_bytes());
    hasher.update(cfg.model.as_bytes());
    hasher.update(cfg.table_format.as_str().as_bytes());
    hasher.update(if cfg.extract_header { b"1" } else { b"0" });
    hasher.update(if cfg.extract_footer { b"1" } else { b"0" });
    // Image payloads are always requested so the first page image can become the EPUB cover.
    hasher.update(b"1");
    // Comic mode is deliberately NOT part of the key: it only changes local
    // post-processing, never the OCR request, so toggling it must reuse the
    // cached payload instead of re-issuing a paid OCR call.
    if let Some(pages) = &cfg.pages {
        let canonical = PageSelection::parse(pages)
            .map(|selection| selection.canonical())
            .unwrap_or_else(|_| pages.trim().to_string());
        hasher.update(b"\0pages:");
        hasher.update(canonical.as_bytes());
    }
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    format!("{:x}", hasher.finalize())
}

pub fn cache_file_path(cfg: &ConvertConfig, cache_key: &str) -> PathBuf {
    cfg.cache_dir.join(format!("{cache_key}{OCR_SUFFIX}"))
}

pub fn metadata_cache_file_path(cfg: &ConvertConfig, cache_key: &str) -> PathBuf {
    cfg.cache_dir.join(format!("{cache_key}{METADATA_SUFFIX}"))
}

pub fn cache_limit_bytes() -> Option<u64> {
    std::env::var(CACHE_LIMIT_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
}

/// Describes entries removed because a user-configured cache limit was reached.
pub fn eviction_warning(evicted: &[String]) -> Option<String> {
    if evicted.is_empty() {
        return None;
    }
    Some(format!(
        "The cache size limit was reached, so these old cache entries were removed: {}. Converting those books again will call the online service again.",
        evicted.join(", ")
    ))
}

/// Loads a cached OCR payload. A missing, unreadable, or corrupt entry is a cache
/// miss and is left in place; a later successful write can replace it, and we never
/// delete a paid result the user did not ask us to remove.
pub fn load_cached_ocr(cfg: &ConvertConfig, cache_key: &str) -> Result<Option<MistralOcrResponse>> {
    if cfg.no_cache {
        return Ok(None);
    }

    let path = cache_file_path(cfg, cache_key);
    let Some(_metadata) = regular_file_metadata(&path) else {
        return Ok(None);
    };
    let Ok(file) = File::open(&path) else {
        return Ok(None);
    };

    match serde_json::from_reader::<_, MistralOcrResponse>(BufReader::new(file)) {
        Ok(payload) => {
            tighten_file_permissions(&path);
            Ok(Some(payload))
        }
        Err(_) => Ok(None),
    }
}

pub fn store_cached_ocr(
    cfg: &ConvertConfig,
    cache_key: &str,
    payload: &MistralOcrResponse,
) -> Result<CacheStoreOutcome> {
    if cfg.no_cache {
        return Ok(CacheStoreOutcome::default());
    }

    store_cached_ocr_with_limit(cfg, cache_key, payload, cache_limit_bytes())
}

fn store_cached_ocr_with_limit(
    cfg: &ConvertConfig,
    cache_key: &str,
    payload: &MistralOcrResponse,
    limit_bytes: Option<u64>,
) -> Result<CacheStoreOutcome> {
    ensure_cache_dir(&cfg.cache_dir)?;
    let json = serde_json::to_string_pretty(payload).map_err(|error| {
        BaegunError::internal(format!("Failed serializing OCR payload: {error}"))
    })?;
    let path = cache_file_path(cfg, cache_key);
    write_atomic_private(&cfg.cache_dir, &path, json.as_bytes())?;

    let evicted = match limit_bytes {
        Some(limit) => enforce_cache_limit(&cfg.cache_dir, limit, Some(&path)).unwrap_or_default(),
        None => Vec::new(),
    };
    Ok(CacheStoreOutcome { evicted })
}

/// Loads previously generated (LLM) metadata for this OCR payload, if cached.
///
/// Shares the OCR cache key so it is invalidated by the same inputs. Corrupt cache
/// files are treated as a miss and left in place rather than a hard error.
pub fn load_cached_metadata(cfg: &ConvertConfig, cache_key: &str) -> Option<BookMetadata> {
    if cfg.no_cache {
        return None;
    }

    let path = metadata_cache_file_path(cfg, cache_key);
    regular_file_metadata(&path)?;
    let file = File::open(&path).ok()?;
    match serde_json::from_reader::<_, BookMetadata>(BufReader::new(file)) {
        Ok(metadata) => {
            tighten_file_permissions(&path);
            Some(metadata)
        }
        Err(_) => None,
    }
}

pub fn store_cached_metadata(
    cfg: &ConvertConfig,
    cache_key: &str,
    metadata: &BookMetadata,
) -> Result<CacheStoreOutcome> {
    if cfg.no_cache {
        return Ok(CacheStoreOutcome::default());
    }

    store_cached_metadata_with_limit(cfg, cache_key, metadata, cache_limit_bytes())
}

fn store_cached_metadata_with_limit(
    cfg: &ConvertConfig,
    cache_key: &str,
    metadata: &BookMetadata,
    limit_bytes: Option<u64>,
) -> Result<CacheStoreOutcome> {
    ensure_cache_dir(&cfg.cache_dir)?;
    let json = serde_json::to_string_pretty(metadata).map_err(|error| {
        BaegunError::internal(format!("Failed serializing generated metadata: {error}"))
    })?;
    let path = metadata_cache_file_path(cfg, cache_key);
    write_atomic_private(&cfg.cache_dir, &path, json.as_bytes())?;

    let evicted = match limit_bytes {
        Some(limit) => enforce_cache_limit(&cfg.cache_dir, limit, Some(&path)).unwrap_or_default(),
        None => Vec::new(),
    };
    Ok(CacheStoreOutcome { evicted })
}

pub fn cache_stats(cache_dir: &Path) -> CacheStats {
    let entries = list_cache_files(cache_dir).unwrap_or_default();
    let ocr_entries = entries
        .iter()
        .filter(|entry| entry.kind == CacheEntryKind::Ocr)
        .count();
    let metadata_entries = entries.len() - ocr_entries;
    let total_bytes = entries.iter().map(|entry| entry.size_bytes).sum();

    CacheStats {
        entries: entries.len(),
        ocr_entries,
        metadata_entries,
        total_bytes,
        limit_bytes: cache_limit_bytes(),
    }
}

pub fn list_cache_entries(cache_dir: &Path) -> Result<Vec<CacheEntryInfo>> {
    let mut entries = list_cache_files(cache_dir)?;
    entries.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });

    Ok(entries
        .into_iter()
        .map(|entry| CacheEntryInfo {
            file_name: entry
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            kind: entry.kind,
            size_bytes: entry.size_bytes,
            modified: Some(format_timestamp(entry.modified)),
        })
        .collect())
}

pub fn clear_cache(cache_dir: &Path) -> Result<CacheClearSummary> {
    let mut summary = CacheClearSummary::default();
    for entry in list_cache_files(cache_dir)? {
        match fs::remove_file(&entry.path) {
            Ok(()) => {
                summary.removed_files += 1;
                summary.freed_bytes += entry.size_bytes;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(BaegunError::bad_args(format!(
                    "Failed removing cache file '{}': {error}",
                    entry.path.display()
                )))
            }
        }
    }
    Ok(summary)
}

fn ensure_cache_dir(dir: &Path) -> Result<()> {
    let existed = dir.is_dir();
    fs::create_dir_all(dir).map_err(|error| {
        BaegunError::internal(format!(
            "Failed creating cache directory '{}': {error}",
            dir.display()
        ))
    })?;
    if !existed {
        tighten_directory_permissions(dir);
    }
    Ok(())
}

fn write_atomic_private(dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temporary = Builder::new()
        .prefix(".baegun-cache-")
        .tempfile_in(dir)
        .map_err(|error| {
            BaegunError::internal(format!(
                "Failed creating temporary cache file in '{}': {error}",
                dir.display()
            ))
        })?;
    temporary.write_all(bytes).map_err(|error| {
        BaegunError::internal(format!(
            "Failed writing temporary cache file for '{}': {error}",
            path.display()
        ))
    })?;
    temporary.as_file().sync_all().map_err(|error| {
        BaegunError::internal(format!(
            "Failed syncing temporary cache file for '{}': {error}",
            path.display()
        ))
    })?;
    temporary.persist(path).map_err(|error| {
        BaegunError::internal(format!(
            "Failed writing cache file '{}': {}",
            path.display(),
            error.error
        ))
    })?;
    tighten_file_permissions(path);
    Ok(())
}

fn regular_file_metadata(path: &Path) -> Option<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let file_type = metadata.file_type();
    (file_type.is_file() && !file_type.is_symlink()).then_some(metadata)
}

fn list_cache_files(cache_dir: &Path) -> Result<Vec<CacheFile>> {
    let entries = match fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(BaegunError::bad_args(format!(
                "Cache path is not a directory: {}",
                cache_dir.display()
            )))
        }
        Err(error) => {
            return Err(BaegunError::internal(format!(
                "Failed reading cache directory '{}': {error}",
                cache_dir.display()
            )))
        }
    };

    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(kind) = cache_entry_kind(&path) else {
            continue;
        };
        let Some(metadata) = regular_file_metadata(&path) else {
            continue;
        };
        files.push(CacheFile {
            path,
            kind,
            size_bytes: metadata.len(),
            modified: metadata.modified().unwrap_or(UNIX_EPOCH),
        });
    }
    Ok(files)
}

fn cache_entry_kind(path: &Path) -> Option<CacheEntryKind> {
    let name = path.file_name()?.to_str()?;
    let (key, kind) = if let Some(key) = name.strip_suffix(OCR_SUFFIX) {
        (key, CacheEntryKind::Ocr)
    } else {
        (
            name.strip_suffix(METADATA_SUFFIX)?,
            CacheEntryKind::Metadata,
        )
    };
    is_cache_key(key).then_some(kind)
}

fn is_cache_key(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn enforce_cache_limit(
    cache_dir: &Path,
    limit_bytes: u64,
    protected: Option<&Path>,
) -> Result<Vec<String>> {
    let mut files = list_cache_files(cache_dir)?;
    let mut total = files
        .iter()
        .map(|file| file.size_bytes)
        .fold(0_u64, u64::saturating_add);
    if total <= limit_bytes {
        return Ok(Vec::new());
    }

    files.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    let mut evicted = Vec::new();
    for file in files {
        if total <= limit_bytes {
            break;
        }
        if protected.is_some_and(|path| path == file.path) {
            continue;
        }
        match fs::remove_file(&file.path) {
            Ok(()) => {
                total = total.saturating_sub(file.size_bytes);
                evicted.push(
                    file.path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| file.path.display().to_string()),
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(file.size_bytes);
            }
            Err(_) => {}
        }
    }
    Ok(evicted)
}

fn format_timestamp(time: SystemTime) -> String {
    let unix_seconds = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix_seconds as i64, 0)
        .map(|timestamp| timestamp.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{unix_seconds}"))
}

#[cfg(unix)]
fn tighten_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn tighten_file_permissions(_path: &Path) {}

#[cfg(unix)]
fn tighten_directory_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn tighten_directory_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::{
        cache_file_path, cache_stats, clear_cache, compute_cache_key, eviction_warning,
        list_cache_entries, load_cached_metadata, load_cached_ocr, metadata_cache_file_path,
        store_cached_metadata, store_cached_metadata_with_limit, store_cached_ocr,
        store_cached_ocr_with_limit, CacheEntryKind,
    };
    use crate::models::{BookMetadata, ConvertConfig, MistralOcrResponse, TableFormat};
    use std::fs;
    use std::path::PathBuf;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baegun-cache-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("temporary cache root should be created");
        dir.join("cache")
    }

    fn sample_payload(markdown: &str) -> MistralOcrResponse {
        serde_json::from_value(serde_json::json!({
            "pages": [{"index": 0, "markdown": markdown}]
        }))
        .expect("sample payload should deserialize")
    }

    fn config_with_cache(cache_dir: PathBuf, no_cache: bool) -> ConvertConfig {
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
            no_cache,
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
    fn comic_mode_does_not_change_cache_key() {
        let mut cfg = config_with_cache(PathBuf::from(".cache"), false);
        let key_without_comic = compute_cache_key(&cfg, b"%PDF-1.4");
        cfg.comic_mode = true;
        let key_with_comic = compute_cache_key(&cfg, b"%PDF-1.4");

        assert_eq!(
            key_without_comic, key_with_comic,
            "comic mode only affects post-processing and must reuse cached OCR"
        );
    }

    #[test]
    fn page_selection_changes_cache_key_only_when_present() {
        let cfg = config_with_cache(PathBuf::from(".cache"), false);
        let base_key = compute_cache_key(&cfg, b"%PDF-1.4");

        let mut ranged = cfg.clone();
        ranged.pages = Some("1-10".to_string());
        let ranged_key = compute_cache_key(&ranged, b"%PDF-1.4");
        assert_ne!(base_key, ranged_key);

        let mut equivalent = cfg.clone();
        equivalent.pages = Some(" 1 - 5 , 6-10 ".to_string());
        assert_eq!(ranged_key, compute_cache_key(&equivalent, b"%PDF-1.4"));
    }

    #[test]
    fn ocr_request_options_change_cache_key() {
        let cfg = config_with_cache(PathBuf::from(".cache"), false);
        let base_key = compute_cache_key(&cfg, b"%PDF-1.4");

        let mut other = cfg.clone();
        other.extract_header = false;
        assert_ne!(base_key, compute_cache_key(&other, b"%PDF-1.4"));

        let mut other = cfg.clone();
        other.model = "mistral-ocr-2505".to_string();
        assert_ne!(base_key, compute_cache_key(&other, b"%PDF-1.4"));

        assert_ne!(base_key, compute_cache_key(&cfg, b"%PDF-1.5"));
    }

    #[test]
    fn existing_1_5_cache_file_is_readable() {
        let root = temp_cache_dir("legacy");
        let cache_dir = root.clone();
        let cfg = config_with_cache(cache_dir.clone(), false);
        fs::create_dir_all(&cache_dir).expect("cache dir should be created");
        let key = compute_cache_key(&cfg, b"%PDF-1.5\nlegacy");
        let path = cache_file_path(&cfg, &key);
        let legacy_json = serde_json::to_string(&sample_payload("legacy page")).unwrap();
        fs::write(&path, legacy_json).expect("legacy cache file should be written");

        let loaded = load_cached_ocr(&cfg, &key)
            .expect("load should not fail")
            .expect("legacy cache file should load");
        assert_eq!(loaded.pages[0].markdown, "legacy page");

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn corrupt_cache_entry_is_a_miss_and_is_left_in_place() {
        let root = temp_cache_dir("corrupt");
        let cfg = config_with_cache(root.clone(), false);
        fs::create_dir_all(&root).expect("cache dir should be created");
        let key = "a".repeat(64);
        let path = cache_file_path(&cfg, &key);
        fs::write(&path, b"{not json").expect("corrupt file should be written");

        assert!(load_cached_ocr(&cfg, &key)
            .expect("corrupt cache should be a miss")
            .is_none());
        assert!(
            path.exists(),
            "corrupt cache entry must not be deleted by a read"
        );

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn large_cache_entry_survives_two_loads() {
        let root = temp_cache_dir("large-read");
        let cfg = config_with_cache(root.clone(), false);
        fs::create_dir_all(&root).expect("cache dir should be created");
        let key = "9".repeat(64);
        let path = cache_file_path(&cfg, &key);
        let file = fs::File::create(&path).expect("large sparse cache file should be created");
        file.set_len(257 * 1024 * 1024)
            .expect("sparse cache file should be resized");
        drop(file);

        assert!(load_cached_ocr(&cfg, &key).unwrap().is_none());
        assert!(load_cached_ocr(&cfg, &key).unwrap().is_none());
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            257 * 1024 * 1024,
            "a read must never delete a large cache entry"
        );

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn batch_over_the_old_default_limit_keeps_all_entries() {
        let root = temp_cache_dir("batch-unlimited");
        let cfg = config_with_cache(root.clone(), false);
        fs::create_dir_all(&root).expect("cache dir should be created");
        for digit in ["7", "8"] {
            let key = digit.repeat(64);
            let path = cache_file_path(&cfg, &key);
            let file = fs::File::create(&path).unwrap();
            file.set_len(300 * 1024 * 1024).unwrap();
            drop(file);
        }

        let outcome =
            store_cached_ocr_with_limit(&cfg, &"6".repeat(64), &sample_payload("new"), None)
                .unwrap();

        assert!(outcome.evicted.is_empty());
        for digit in ["6", "7", "8"] {
            assert!(cache_file_path(&cfg, &digit.repeat(64)).exists());
        }

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn cache_directory_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_cache_dir("private");
        let cfg = config_with_cache(root.clone(), false);
        let payload = sample_payload("private page");
        let key = "b".repeat(64);
        store_cached_ocr(&cfg, &key, &payload).expect("cache write should succeed");

        let dir_mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::metadata(cache_file_path(&cfg, &key))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn failed_cache_write_does_not_leave_partial_file() {
        let root = temp_cache_dir("atomic");
        let cfg = config_with_cache(root.clone(), false);
        let payload = sample_payload("atomic page");
        let key = "c".repeat(64);
        store_cached_ocr(&cfg, &key, &payload).expect("first write should succeed");
        store_cached_ocr(&cfg, &key, &sample_payload("updated page"))
            .expect("overwrite should succeed");

        let loaded = load_cached_ocr(&cfg, &key)
            .expect("load should succeed")
            .expect("entry should exist");
        assert_eq!(loaded.pages[0].markdown, "updated page");

        let names = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, vec![format!("{key}.ocr.json")]);

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn store_reports_error_when_cache_path_is_a_file() {
        let root = temp_cache_dir("not-a-dir");
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::write(&root, b"not a directory").unwrap();
        let cfg = config_with_cache(root.clone(), false);

        let error = store_cached_ocr(&cfg, "key", &sample_payload("x"))
            .expect_err("cache write should fail");
        assert!(error.message.contains("cache directory"));
        assert_eq!(fs::read(&root).unwrap(), b"not a directory");

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn eviction_removes_oldest_entries_when_over_limit() {
        let root = temp_cache_dir("evict");
        let cfg = config_with_cache(root.clone(), false);
        let payload = sample_payload("content that is reasonably long for a cache entry");

        let old_key = "1".repeat(64);
        let new_key = "2".repeat(64);
        store_cached_ocr_with_limit(&cfg, &old_key, &payload, None).unwrap();
        let one_entry_size = fs::metadata(cache_file_path(&cfg, &old_key)).unwrap().len();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let outcome =
            store_cached_ocr_with_limit(&cfg, &new_key, &payload, Some(one_entry_size + 16))
                .unwrap();

        assert!(!cache_file_path(&cfg, &old_key).exists());
        assert!(cache_file_path(&cfg, &new_key).exists());
        assert_eq!(outcome.evicted, vec![format!("{old_key}.ocr.json")]);
        let warning = eviction_warning(&outcome.evicted).expect("eviction should warn");
        assert!(warning.contains(&format!("{old_key}.ocr.json")));

        let stats = cache_stats(&root);
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.ocr_entries, 1);
        assert_eq!(stats.total_bytes, one_entry_size);

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn eviction_keeps_newly_written_entry_even_when_it_exceeds_limit() {
        let root = temp_cache_dir("evict-large");
        let cfg = config_with_cache(root.clone(), false);
        let payload = sample_payload("this single entry is larger than the tiny limit");

        let key = "3".repeat(64);
        store_cached_ocr_with_limit(&cfg, &key, &payload, Some(1)).unwrap();
        assert!(cache_file_path(&cfg, &key).exists());
        assert_eq!(list_cache_entries(&root).unwrap().len(), 1);

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn clear_and_list_only_touch_generated_cache_files() {
        let root = temp_cache_dir("manage");
        let cfg = config_with_cache(root.clone(), false);
        fs::create_dir_all(&root).unwrap();
        let key = "4".repeat(64);
        store_cached_ocr(&cfg, &key, &sample_payload("one")).unwrap();
        store_cached_metadata(&cfg, &key, &BookMetadata::default()).unwrap();
        fs::write(root.join("notes.txt"), b"keep me").unwrap();
        fs::write(root.join("not-a-key.ocr.json"), b"keep me too").unwrap();

        let entries = list_cache_entries(&root).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries
            .iter()
            .any(|entry| entry.kind == CacheEntryKind::Ocr));
        assert!(entries
            .iter()
            .any(|entry| entry.kind == CacheEntryKind::Metadata));

        let cleared = clear_cache(&root).unwrap();
        assert_eq!(cleared.removed_files, 2);
        assert!(cleared.freed_bytes > 0);
        assert!(!cache_file_path(&cfg, &key).exists());
        assert!(!metadata_cache_file_path(&cfg, &key).exists());
        assert!(root.join("notes.txt").exists());
        assert!(root.join("not-a-key.ocr.json").exists());

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn metadata_round_trips_through_cache() {
        let root = temp_cache_dir("metadata");
        let cfg = config_with_cache(root.clone(), false);

        assert!(load_cached_metadata(&cfg, "key").is_none());

        let metadata = BookMetadata {
            title: Some("Cached Title".to_string()),
            subjects: vec!["history".to_string()],
            ..BookMetadata::default()
        };
        store_cached_metadata(&cfg, "key", &metadata).expect("store should succeed");

        let loaded = load_cached_metadata(&cfg, "key").expect("metadata should be cached");
        assert_eq!(loaded.title.as_deref(), Some("Cached Title"));
        assert_eq!(loaded.subjects, vec!["history".to_string()]);

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn metadata_write_shares_cache_limit() {
        let root = temp_cache_dir("metadata-limit");
        let cfg = config_with_cache(root.clone(), false);
        let payload = sample_payload("larger payload to consume the limit");
        let old_key = "5".repeat(64);
        let new_key = "6".repeat(64);
        store_cached_ocr_with_limit(&cfg, &old_key, &payload, None).unwrap();
        let old_size = fs::metadata(cache_file_path(&cfg, &old_key)).unwrap().len();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let outcome = store_cached_metadata_with_limit(
            &cfg,
            &new_key,
            &BookMetadata {
                title: Some("Title".to_string()),
                ..BookMetadata::default()
            },
            Some(old_size + 1),
        )
        .unwrap();

        assert_eq!(outcome.evicted, vec![format!("{old_key}.ocr.json")]);

        assert!(!cache_file_path(&cfg, &old_key).exists());
        assert!(metadata_cache_file_path(&cfg, &new_key).exists());

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn no_cache_disables_metadata_cache() {
        let root = temp_cache_dir("metadata-nocache");
        let cfg = config_with_cache(root.clone(), true);

        store_cached_metadata(&cfg, "key", &BookMetadata::default()).expect("store should no-op");
        assert!(load_cached_metadata(&cfg, "key").is_none());
        assert!(!root.exists());

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn no_cache_disables_ocr_cache() {
        let root = temp_cache_dir("ocr-nocache");
        let cfg = config_with_cache(root.clone(), true);

        store_cached_ocr(&cfg, "key", &sample_payload("x")).expect("store should no-op");
        assert!(load_cached_ocr(&cfg, "key").unwrap().is_none());
        assert!(!root.exists());

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }
    #[test]
    fn provider_changes_cache_key() {
        let dir = std::env::temp_dir().join("baegun-provider-cache-key");
        let mut mistral = config_with_cache(dir.clone(), false);
        let mut llama = mistral.clone();
        llama.provider = crate::models::OcrBackend::LlamaParse;
        mistral.provider = crate::models::OcrBackend::Mistral;
        let pdf = b"%PDF-1.4 sample";
        assert_ne!(
            compute_cache_key(&mistral, pdf),
            compute_cache_key(&llama, pdf)
        );
    }
}
