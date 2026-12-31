//! The content security policy that travels with the packaged app.
//!
//! Tauri has two slots: `csp` is sent with every page of the packaged app and
//! `devCsp` with the pages of the development server. These tests read the
//! real configuration and ask what each policy lets the page connect to, so
//! the allowances that hot reload needs stay out of the packaged app.

use serde_json::Value;

const CONFIG: &str = include_str!("../tauri.conf.json");
const CONNECT: &str = "connect-src";
const OBJECT: &str = "object-src";

#[test]
fn packaged_app_connects_only_to_itself_and_to_the_message_channel() {
    let csp = policy("csp");

    for origin in ["tauri://localhost", "http://tauri.localhost"] {
        assert!(
            allows(
                &csp,
                CONNECT,
                origin,
                &format!("{origin}/_app/immutable/chunk.js")
            ),
            "the page must load its own parts from {origin}"
        );
    }
    // The channel the page uses to call the Rust side, on every system.
    for channel in [
        "ipc://localhost/plugin%3Aapp%7Cversion",
        "http://ipc.localhost/plugin%3Aapp%7Cversion",
        "https://ipc.localhost/plugin%3Aapp%7Cversion",
    ] {
        assert!(
            allows(&csp, CONNECT, "tauri://localhost", channel),
            "{channel} must stay allowed"
        );
    }
}

#[test]
fn packaged_app_cannot_open_sockets_or_reach_other_addresses() {
    let csp = policy("csp");

    for (origin, url) in [
        ("tauri://localhost", "wss://example.com/socket"),
        ("tauri://localhost", "ws://localhost:1421/"),
        ("tauri://localhost", "http://localhost:1420/x"),
        ("http://tauri.localhost", "https://api.mistral.ai/v1/ocr"),
        ("http://tauri.localhost", "http://127.0.0.1:8080/"),
        ("http://tauri.localhost", "ftp://example.com/file"),
    ] {
        assert!(
            !allows(&csp, CONNECT, origin, url),
            "the packaged app must not be allowed to connect to {url}"
        );
    }
}

#[test]
fn packaged_app_embeds_nothing() {
    let csp = policy("csp");

    assert!(!allows(
        &csp,
        OBJECT,
        "tauri://localhost",
        "tauri://localhost/x.swf"
    ));
    assert!(!allows(
        &csp,
        OBJECT,
        "tauri://localhost",
        "https://example.com/x.pdf"
    ));
}

#[test]
fn development_keeps_the_hot_reload_connections() {
    let dev = policy("devCsp");

    for url in [
        "ws://localhost:1421/",
        "http://localhost:1420/x",
        "ws://localhost:1420/",
    ] {
        assert!(
            allows(&dev, CONNECT, "http://localhost:1420", url),
            "{url} is needed in development"
        );
    }
}

fn policy(field: &str) -> String {
    let config: Value = serde_json::from_str(CONFIG).expect("tauri.conf.json is JSON");
    config["app"]["security"][field]
        .as_str()
        .unwrap_or_else(|| panic!("app.security.{field} is missing"))
        .to_owned()
}

/// Does `directive` of `policy` let a page loaded from `origin` fetch `url`?
/// Covers the source expressions this configuration uses: `'none'`, `'self'`,
/// a scheme with any host (`ipc:`) and a scheme with a host.
fn allows(policy: &str, directive: &str, origin: &str, url: &str) -> bool {
    let Some((scheme, host)) = split_url(url) else {
        return false;
    };
    let (own_scheme, own_host) = split_url(origin).expect("the page origin is a URL");

    sources(policy, directive).any(|source| match source {
        "'none'" => false,
        "'self'" => scheme == own_scheme && host == own_host,
        _ => match source.strip_suffix(':') {
            Some(bare) => scheme == bare,
            None => matches!(split_url(source), Some((s, h)) if scheme == s && host == h),
        },
    })
}

/// The source expressions of one directive of a policy.
fn sources<'a>(policy: &'a str, directive: &str) -> impl Iterator<Item = &'a str> {
    policy
        .split(';')
        .filter_map(|part| part.trim().split_once(char::is_whitespace))
        .find(|(name, _)| *name == directive)
        .map(|(_, list)| list)
        .into_iter()
        .flat_map(str::split_whitespace)
}

/// Splits `scheme://host[:port][/path]` into its scheme and its host with the
/// port. Anything else (a bare scheme such as `ipc:`, a keyword) is `None`.
fn split_url(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if scheme.is_empty() || host.is_empty() {
        return None;
    }
    Some((scheme, host))
}
