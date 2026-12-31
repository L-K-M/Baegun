use crate::errors::{BaegunError, Result};
use crate::models::OcrBackend;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::Builder;

const PENDING_FILE_NAME: &str = "pending-remote-cleanup.json";
const PENDING_LLAMAPARSE_FILE_NAME: &str = "pending-llamaparse-cleanup.json";
const MAX_PENDING_IDS: usize = 100;
const MAX_PENDING_FILE_BYTES: u64 = 256 * 1024;

/// Upload identifiers whose deletion from the online service has not been confirmed.
/// Stored in the cache directory with owner-only permissions so a later run can try
/// again after a transient failure or a crash.
pub(crate) fn load_pending_cleanup(cache_dir: &Path) -> Vec<String> {
    load_pending_cleanup_for(OcrBackend::Mistral, cache_dir)
}

pub(crate) fn load_pending_cleanup_for(backend: OcrBackend, cache_dir: &Path) -> Vec<String> {
    let path = pending_file_path(backend, cache_dir);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return Vec::new(),
    };
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Vec::new();
    }
    if metadata.len() > MAX_PENDING_FILE_BYTES {
        return Vec::new();
    }
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(_) => return Vec::new(),
    };
    let ids = match serde_json::from_str::<Vec<String>>(&raw) {
        Ok(ids) => ids,
        Err(_) => return Vec::new(),
    };

    let mut unique = Vec::new();
    for id in ids {
        if is_valid_remote_file_id(&id) && !unique.contains(&id) {
            unique.push(id);
        }
    }
    unique
}

pub(crate) fn save_pending_cleanup(cache_dir: &Path, ids: &[String]) -> Result<()> {
    save_pending_cleanup_for(OcrBackend::Mistral, cache_dir, ids)
}

pub(crate) fn save_pending_cleanup_for(
    backend: OcrBackend,
    cache_dir: &Path,
    ids: &[String],
) -> Result<()> {
    let path = pending_file_path(backend, cache_dir);
    let valid = ids
        .iter()
        .filter(|id| is_valid_remote_file_id(id))
        .cloned()
        .collect::<Vec<_>>();
    if valid.is_empty() {
        return match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(BaegunError::internal(format!(
                "Failed removing pending remote cleanup file '{}': {error}",
                path.display()
            ))),
        };
    }

    let start = valid.len().saturating_sub(MAX_PENDING_IDS);
    let kept = &valid[start..];
    let json = serde_json::to_string_pretty(kept).map_err(|error| {
        BaegunError::internal(format!(
            "Failed serializing pending remote cleanup: {error}"
        ))
    })?;

    let existed = cache_dir.is_dir();
    fs::create_dir_all(cache_dir).map_err(|error| {
        BaegunError::internal(format!(
            "Failed creating cache directory '{}': {error}",
            cache_dir.display()
        ))
    })?;
    if !existed {
        tighten_directory_permissions(cache_dir);
    }

    let mut temporary = Builder::new()
        .prefix(".baegun-cleanup-")
        .tempfile_in(cache_dir)
        .map_err(|error| {
            BaegunError::internal(format!(
                "Failed creating temporary cleanup file in '{}': {error}",
                cache_dir.display()
            ))
        })?;
    temporary.write_all(json.as_bytes()).map_err(|error| {
        BaegunError::internal(format!(
            "Failed writing pending remote cleanup file '{}': {error}",
            path.display()
        ))
    })?;
    temporary.persist(&path).map_err(|error| {
        BaegunError::internal(format!(
            "Failed writing pending remote cleanup file '{}': {}",
            path.display(),
            error.error
        ))
    })?;
    tighten_file_permissions(&path);
    Ok(())
}

pub(crate) fn record_pending_cleanup(cache_dir: &Path, file_id: &str) -> Result<()> {
    record_pending_cleanup_for(OcrBackend::Mistral, cache_dir, file_id)
}

pub(crate) fn record_pending_cleanup_for(
    backend: OcrBackend,
    cache_dir: &Path,
    file_id: &str,
) -> Result<()> {
    if !is_valid_remote_file_id(file_id) {
        return Err(BaegunError::api(
            "The online service returned an invalid file identifier.",
        ));
    }
    let mut ids = load_pending_cleanup_for(backend, cache_dir);
    if !ids.iter().any(|existing| existing == file_id) {
        ids.push(file_id.to_owned());
    }
    save_pending_cleanup_for(backend, cache_dir, &ids)
}

/// The service returns opaque identifiers. Restrict them to characters safe to put in
/// a request path and to store, rather than trusting an arbitrary response string.
pub(crate) fn is_valid_remote_file_id(file_id: &str) -> bool {
    !file_id.is_empty()
        && file_id.len() <= 128
        && file_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn pending_file_path(backend: OcrBackend, cache_dir: &Path) -> PathBuf {
    let name = match backend {
        OcrBackend::Mistral => PENDING_FILE_NAME,
        OcrBackend::LlamaParse => PENDING_LLAMAPARSE_FILE_NAME,
    };
    cache_dir.join(name)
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
        is_valid_remote_file_id, load_pending_cleanup, load_pending_cleanup_for,
        record_pending_cleanup, record_pending_cleanup_for, save_pending_cleanup,
    };
    use crate::models::OcrBackend;
    use std::fs;
    use std::path::PathBuf;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "baegun-remote-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn rejects_unsafe_remote_file_ids() {
        assert!(is_valid_remote_file_id(
            "123e4567-e89b-12d3-a456-426614174000"
        ));
        assert!(is_valid_remote_file_id("abc_DEF-123"));
        assert!(!is_valid_remote_file_id(""));
        assert!(!is_valid_remote_file_id("../other"));
        assert!(!is_valid_remote_file_id("id/with/slash"));
        assert!(!is_valid_remote_file_id("id with space"));
        assert!(!is_valid_remote_file_id(&"a".repeat(129)));
    }

    #[test]
    fn pending_ids_round_trip_and_deduplicate() {
        let dir = temp_cache_dir("roundtrip");
        record_pending_cleanup(&dir, "file-one").unwrap();
        record_pending_cleanup(&dir, "file-one").unwrap();
        record_pending_cleanup(&dir, "file-two").unwrap();

        assert_eq!(
            load_pending_cleanup(&dir),
            vec!["file-one".to_string(), "file-two".to_string()]
        );

        save_pending_cleanup(&dir, &["file-two".to_string()]).unwrap();
        assert_eq!(load_pending_cleanup(&dir), vec!["file-two".to_string()]);

        save_pending_cleanup(&dir, &[]).unwrap();
        assert!(load_pending_cleanup(&dir).is_empty());
        assert!(!dir.join("pending-remote-cleanup.json").exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_file_is_private_and_corrupt_file_is_ignored() {
        let dir = temp_cache_dir("corrupt");
        record_pending_cleanup(&dir, "file-one").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("pending-remote-cleanup.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        fs::write(dir.join("pending-remote-cleanup.json"), b"{broken").unwrap();
        assert!(load_pending_cleanup(&dir).is_empty());

        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn pending_cleanup_files_are_separate_per_provider() {
        let dir = temp_cache_dir("providers");
        record_pending_cleanup(&dir, "mistral-file").unwrap();
        record_pending_cleanup_for(OcrBackend::LlamaParse, &dir, "llama-job").unwrap();

        assert_eq!(load_pending_cleanup(&dir), vec!["mistral-file".to_string()]);
        assert_eq!(
            load_pending_cleanup_for(OcrBackend::LlamaParse, &dir),
            vec!["llama-job".to_string()]
        );

        let _ = fs::remove_dir_all(dir);
    }
}
