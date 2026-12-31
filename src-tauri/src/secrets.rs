use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SECRETS_DIR: &str = "secrets";
const API_KEY_FILE: &str = "api-key";
const MAX_API_KEY_LEN: usize = 512;

pub(crate) fn api_key_path(config_dir: &Path) -> PathBuf {
    config_dir.join(SECRETS_DIR).join(API_KEY_FILE)
}

/// Loads the saved key without exposing it to the window. Symlinks and unreadable
/// files are treated as "no saved key" rather than followed.
pub(crate) fn load_api_key(config_dir: &Path) -> Option<String> {
    let path = api_key_path(config_dir);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return None;
    }
    if metadata.len() > MAX_API_KEY_LEN as u64 + 8 {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    validate_api_key(&raw).ok()
}

pub(crate) fn store_api_key(config_dir: &Path, key: &str) -> Result<(), String> {
    let cleaned = validate_api_key(key)?;

    let directory = config_dir.join(SECRETS_DIR);
    let existed = directory.is_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Could not create the key storage folder: {error}"))?;
    if !existed {
        tighten_directory_permissions(&directory);
    }

    write_private_atomic(&api_key_path(config_dir), cleaned.as_bytes())
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| "The key file path has no parent directory.".to_string())?;
    let mut temporary_path = None;
    for attempt in 0..16_u32 {
        let candidate = directory.join(format!(
            ".baegun-key-{}-{}-{attempt}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(mut file) => {
                file.write_all(bytes)
                    .map_err(|error| format!("Could not write the key file: {error}"))?;
                file.sync_all()
                    .map_err(|error| format!("Could not save the key file: {error}"))?;
                temporary_path = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Could not create a temporary key file: {error}")),
        }
    }
    let temporary = temporary_path
        .ok_or_else(|| "Could not create a unique temporary key file.".to_string())?;

    #[cfg(windows)]
    {
        let _ = fs::remove_file(path);
    }
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("Could not save the key file '{}': {error}", path.display())
    })?;
    tighten_file_permissions(path);
    Ok(())
}

pub(crate) fn clear_api_key(config_dir: &Path) -> Result<(), String> {
    let path = api_key_path(config_dir);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Could not remove the saved key '{}': {error}",
            path.display()
        )),
    }
}

fn validate_api_key(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("Enter a Mistral API key first.".to_string());
    }
    if trimmed.len() > MAX_API_KEY_LEN {
        return Err("The API key is too long to be a Mistral API key.".to_string());
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("The API key must be a single line without spaces.".to_string());
    }
    Ok(trimmed.to_string())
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
    use super::{api_key_path, clear_api_key, load_api_key, store_api_key};
    use std::fs;
    use std::path::PathBuf;

    fn temp_config_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baegun-secrets-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn stores_loads_replaces_and_clears_api_key() {
        let dir = temp_config_dir("roundtrip");
        assert!(load_api_key(&dir).is_none());

        store_api_key(&dir, "  first-key  ").unwrap();
        assert_eq!(load_api_key(&dir).as_deref(), Some("first-key"));

        store_api_key(&dir, "second-key").unwrap();
        assert_eq!(load_api_key(&dir).as_deref(), Some("second-key"));

        clear_api_key(&dir).unwrap();
        assert!(load_api_key(&dir).is_none());
        clear_api_key(&dir).unwrap();

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_empty_and_malformed_keys() {
        let dir = temp_config_dir("validation");
        assert!(store_api_key(&dir, "   ").is_err());
        assert!(store_api_key(&dir, "key with spaces").is_err());
        assert!(store_api_key(&dir, "line\nbreak").is_err());
        assert!(store_api_key(&dir, &"a".repeat(600)).is_err());
        assert!(load_api_key(&dir).is_none());
        assert!(!api_key_path(&dir).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn saved_key_and_folder_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_config_dir("private");
        store_api_key(&dir, "secret-key").unwrap();

        let folder_mode = fs::metadata(dir.join("secrets"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(folder_mode, 0o700);
        let file_mode = fs::metadata(api_key_path(&dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn loading_does_not_follow_a_symlink() {
        use std::os::unix::fs::symlink;

        let dir = temp_config_dir("symlink");
        fs::create_dir_all(dir.join("secrets")).unwrap();
        let target = dir.join("elsewhere");
        fs::write(&target, "secret-key").unwrap();
        symlink(&target, api_key_path(&dir)).unwrap();

        assert!(load_api_key(&dir).is_none());
        assert!(target.exists());

        let _ = fs::remove_dir_all(dir);
    }
}
