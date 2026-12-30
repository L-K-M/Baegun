//! Lightweight "is there a newer release on GitHub?" check.
//!
//! Mirrors the in-app update notice used by the sibling apps: it only *tells* the user
//! a newer version exists and links them to the GitHub release page — it never
//! downloads or installs anything (no Tauri updater plugin). The check runs in Rust so
//! it needs no CSP/`connect-src` changes and no extra dependency (reuses `reqwest`).
//!
//! To reuse in another app, copy this file, set `OWNER`/`REPO`, register
//! `updates::check_for_update` in the Tauri `invoke_handler`, and add the frontend
//! `updateChecker.ts` + `UpdateNotice.svelte`.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::time::Duration;

/// The GitHub repository whose releases are checked.
const OWNER: &str = "L-K-M";
const REPO: &str = "Baegun";
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/L-K-M/Baegun/releases/latest";

/// GitHub answers within seconds. A network that swallows packets instead of
/// refusing them would hold a request without this limit for minutes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
}

/// What the frontend needs to show the notice. `None` from the command means "no newer
/// release" (or the check couldn't run); the UI then shows nothing.
#[derive(Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub url: String,
    pub notes: Option<String>,
}

/// Queries the repo's latest published release and returns it only when it's newer than
/// the running app (`CARGO_PKG_VERSION`, kept in step with the release tag by
/// `scripts/release.sh`). A missing release or any network/parse failure is reported as
/// an error string; the frontend treats failures as "nothing to show".
#[tauri::command]
pub async fn check_self_update() -> Result<Option<UpdateInfo>, String> {
    check_for_update(
        env!("CARGO_PKG_VERSION"),
        LATEST_RELEASE_URL,
        REQUEST_TIMEOUT,
    )
    .await
}

/// Asks `endpoint` for the latest release and compares its tag with `current`.
async fn check_for_update(
    current: &str,
    endpoint: &str,
    timeout: Duration,
) -> Result<Option<UpdateInfo>, String> {
    let client = reqwest::Client::builder()
        // GitHub's API requires a User-Agent.
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())?;

    let response = client
        .get(endpoint)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|error| describe(&error))?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // the repo has no published release yet
    }
    if !response.status().is_success() {
        return Err(format!(
            "GitHub returned HTTP {}",
            response.status().as_u16()
        ));
    }

    let release: GitHubRelease = response.json().await.map_err(|error| describe(&error))?;
    if release.draft {
        return Ok(None);
    }

    if is_newer(&release.tag_name, current) {
        Ok(Some(UpdateInfo {
            version: normalize(&release.tag_name),
            url: release.html_url,
            notes: release.body.filter(|b| !b.trim().is_empty()),
        }))
    } else {
        Ok(None)
    }
}

/// The error and its causes on one line. The message of a request error names
/// only the address; whether it timed out or was refused is in the cause.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(error);
    while let Some(current) = cause {
        text.push_str(": ");
        text.push_str(&current.to_string());
        cause = current.source();
    }
    text
}

/// Opens this project's GitHub release page in the user's default browser.
#[tauri::command]
pub fn open_release_url(url: String) -> Result<(), String> {
    if !is_allowed_release_url(&url) {
        return Err("Only Baegun's HTTPS GitHub release pages may be opened".to_string());
    }
    open::that(&url).map_err(|e| e.to_string()).map(|_| ())
}

fn is_allowed_release_url(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };

    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }

    let release_root = format!("/{OWNER}/{REPO}/releases");
    url.path() == release_root
        || url
            .path()
            .strip_prefix(&release_root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Drops a leading `v`/`V` (Git tags) leaving the bare version.
fn normalize(version: &str) -> String {
    version.trim_start_matches(['v', 'V']).to_string()
}

/// A version as the release tags write it: `1.6.0`, with an optional pre-release
/// (`-rc.1`) and build part (`+7`).
struct Version {
    numbers: [u64; 3],
    prerelease: Vec<String>,
}

/// Reads a tag. Shorter numbers are padded (`1.6` is `1.6.0`). Anything with a part
/// that is not a number is not a version.
fn parse_version(text: &str) -> Option<Version> {
    let text = normalize(text);
    let end_of_numbers = text.find(['-', '+']).unwrap_or(text.len());
    let core = &text[..end_of_numbers];
    // What follows the numbers: `-rc.1`, `+7`, `-rc.1+7` or nothing.
    let suffix = &text[end_of_numbers..];
    let prerelease = match suffix.strip_prefix('-') {
        Some(rest) => rest.split_once('+').map_or(rest, |(pre, _)| pre),
        None => "",
    };
    let prerelease: Vec<String> = prerelease
        .split('.')
        .map(|part| part.trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect();

    let mut numbers = [0_u64; 3];
    let parts: Vec<&str> = core.split('.').map(str::trim).collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    for (slot, part) in numbers.iter_mut().zip(parts) {
        *slot = part.parse().ok()?;
    }
    Some(Version {
        numbers,
        prerelease,
    })
}

/// "Is `latest` a higher version than `current`?" in the order of semantic
/// versioning: by the three numbers, then a release above its pre-releases, then
/// pre-releases by their identifiers. The build part does not count. A tag that is
/// not a version is never newer, so a notice is not shown on a guess.
fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(latest), Some(current)) => compare(&latest, &current) == Ordering::Greater,
        _ => false,
    }
}

fn compare(latest: &Version, current: &Version) -> Ordering {
    latest
        .numbers
        .cmp(&current.numbers)
        .then_with(|| compare_prerelease(&latest.prerelease, &current.prerelease))
}

fn compare_prerelease(latest: &[String], current: &[String]) -> Ordering {
    match (latest.is_empty(), current.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => {
            for (latest, current) in latest.iter().zip(current) {
                let order = compare_identifier(latest, current);
                if order != Ordering::Equal {
                    return order;
                }
            }
            // A longer pre-release adds identifiers to the same ones: `rc.1.2` is above `rc.1`.
            latest.len().cmp(&current.len())
        }
    }
}

/// Numeric identifiers compare as numbers and sort below alphanumeric ones, which
/// compare as text.
fn compare_identifier(latest: &str, current: &str) -> Ordering {
    match (latest.parse::<u64>(), current.parse::<u64>()) {
        (Ok(latest), Ok(current)) => latest.cmp(&current),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        _ => latest.cmp(current),
    }
}

#[cfg(test)]
mod tests {
    use super::{check_for_update, is_allowed_release_url, is_newer};
    use std::io::Read;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    #[test]
    fn compares_versions_numerically() {
        assert!(is_newer("v1.10.0", "1.9.0"));
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(!is_newer("1.2", "1.2.0")); // equal
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.0", "1.0.0"));
    }

    #[test]
    fn release_after_its_pre_release_is_newer() {
        assert!(is_newer("1.6.0", "1.6.0-rc.1"));
        assert!(is_newer("1.6.0-rc.2", "1.6.0-rc.1"));
        assert!(is_newer("1.6.0-rc.10", "1.6.0-rc.2"));
        assert!(!is_newer("1.6.0-rc.1", "1.6.0"));
        assert!(!is_newer("v1.6.0", "1.6.0+build.7"));
    }

    #[test]
    fn versions_it_cannot_read_are_not_newer() {
        assert!(!is_newer("latest", "1.5.0"));
        assert!(!is_newer("1.6.x", "1.5.0"));
        assert!(!is_newer("", "1.5.0"));
        assert!(!is_newer("1.6.0", "unknown"));
    }

    #[test]
    fn request_gives_up_after_its_timeout() {
        // A server that accepts the connection and never answers.
        let listener = TcpListener::bind("127.0.0.1:0").expect("local port");
        let endpoint = format!("http://{}/releases/latest", listener.local_addr().unwrap());
        let never_answers = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("a connection");
            let mut received = [0_u8; 1024];
            // Reads the request and then waits, until the client gives up and closes.
            while let Ok(count) = socket.read(&mut received) {
                if count == 0 {
                    break;
                }
            }
        });

        let started = Instant::now();
        let result = tauri::async_runtime::block_on(check_for_update(
            "1.5.0",
            &endpoint,
            Duration::from_millis(500),
        ));
        let elapsed = started.elapsed();

        let message = match result {
            Err(message) => message,
            Ok(_) => panic!("a server that never answers is an error"),
        };
        assert!(message.contains("timed out"), "{message}");
        assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
        never_answers.join().expect("the server thread ends");
    }

    #[test]
    fn allows_only_project_github_release_urls() {
        assert!(is_allowed_release_url(
            "https://github.com/L-K-M/Baegun/releases/latest"
        ));
        assert!(is_allowed_release_url(
            "https://github.com/L-K-M/Baegun/releases/tag/v1.0.0"
        ));

        assert!(!is_allowed_release_url(
            "http://github.com/L-K-M/Baegun/releases/latest"
        ));
        assert!(!is_allowed_release_url(
            "https://github.example/L-K-M/Baegun/releases/latest"
        ));
        assert!(!is_allowed_release_url(
            "https://github.com/L-K-M/Baegun/releases-archive/latest"
        ));
        assert!(!is_allowed_release_url(
            "https://github.com/another/project/releases/latest"
        ));
        assert!(!is_allowed_release_url(
            "https://github.com:8443/L-K-M/Baegun/releases/latest"
        ));
    }
}
