//! The notices of other people's work that the packages carry.
//!
//! `scripts/third-party-notices.mjs` writes them from `Cargo.lock`, the
//! archives in the cargo registry, `node_modules` and `src-tauri/licenses`.
//! These tests tie the notices to what is locked, so a package cannot join or
//! leave without the notices following.

use serde_json::Value;
use std::collections::BTreeSet;

const CONFIG: &str = include_str!("../tauri.conf.json");
const LOCK: &str = include_str!("../../Cargo.lock");
const FRONTEND: &str = include_str!("../licenses/frontend.json");
const NPM_LOCK: &str = include_str!("../../package-lock.json");
const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");
const STANDARD_LIBRARY_NOTICES: &str = include_str!("../RUST-STANDARD-LIBRARY-COPYRIGHT.html");

/// The names of the packages from crates.io in `Cargo.lock`.
fn registry_packages() -> BTreeSet<String> {
    LOCK.split("[[package]]")
        .skip(1)
        .filter(|package| package.contains("source = \"registry+"))
        .filter_map(|package| {
            package
                .lines()
                .find_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        })
        .map(str::to_owned)
        .collect()
}

/// The names that start the entries of one section of the notices. A section
/// heading has a rule under it; an entry gives a name, a version and texts.
fn entries(section: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = NOTICES.lines().collect();
    let start = lines
        .windows(2)
        .position(|pair| pair[0].starts_with(&format!("{section} (")) && is_rule(pair[1]))
        .unwrap_or_else(|| panic!("the notices have no section {section}"));
    let end = lines[start + 2..]
        .windows(2)
        .position(|pair| pair[0].starts_with(char::is_uppercase) && is_rule(pair[1]))
        .map_or(lines.len(), |offset| start + 2 + offset);

    lines[start + 2..end]
        .iter()
        .filter(|line| line.contains(" - ["))
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

fn is_rule(line: &str) -> bool {
    line.len() > 8 && line.chars().all(|character| character == '-')
}

fn missing(listed: &BTreeSet<String>, expected: &BTreeSet<String>) -> Vec<String> {
    expected.difference(listed).cloned().collect()
}

#[test]
fn every_rust_package_of_the_lock_file_is_listed() {
    let locked = registry_packages();
    let listed = entries("Rust packages");

    let not_listed = missing(&listed, &locked);
    let not_locked = missing(&locked, &listed);
    assert!(
        not_listed.is_empty() && not_locked.is_empty(),
        "the notices and Cargo.lock disagree.\n  in Cargo.lock, not in the notices: {not_listed:?}\n  in the notices, not in Cargo.lock: {not_locked:?}\n  Run `node scripts/third-party-notices.mjs`."
    );
}

#[test]
fn every_package_of_the_window_is_listed() {
    let frontend: Value = serde_json::from_str(FRONTEND).expect("frontend.json is JSON");
    let npm_lock: Value = serde_json::from_str(NPM_LOCK).expect("package-lock.json is JSON");
    let locked = npm_lock["packages"]
        .as_object()
        .expect("the packages of package-lock.json");
    let listed = entries("The window");

    for package in frontend["packages"]
        .as_array()
        .expect("frontend.json lists packages")
    {
        let name = package["name"].as_str().expect("a package name");
        assert!(
            locked.contains_key(&format!("node_modules/{name}")),
            "frontend.json names {name}, which package-lock.json does not have"
        );
        assert!(
            listed.contains(name),
            "the notices do not list {name}; run `node scripts/third-party-notices.mjs`"
        );
    }
}

#[test]
fn the_packages_carry_the_notices() {
    let config: Value = serde_json::from_str(CONFIG).expect("tauri.conf.json is JSON");
    let resources: Vec<&str> = config["bundle"]["resources"]
        .as_array()
        .expect("bundle.resources lists the notices")
        .iter()
        .filter_map(Value::as_str)
        .collect();

    for file in [
        "THIRD-PARTY-NOTICES.txt",
        "RUST-STANDARD-LIBRARY-COPYRIGHT.html",
    ] {
        assert!(
            resources.contains(&file),
            "bundle.resources does not ship {file}"
        );
    }
}

#[test]
fn the_standard_library_notices_are_the_toolchain_s() {
    assert!(
        STANDARD_LIBRARY_NOTICES.contains("Copyright notices for The Rust Standard Library"),
        "RUST-STANDARD-LIBRARY-COPYRIGHT.html is not the COPYRIGHT-library.html of a toolchain"
    );
}

#[test]
fn the_fonts_keep_their_own_licence() {
    let fonts = NOTICES
        .split_once("\nFonts (")
        .expect("the notices have a Fonts section")
        .1
        .lines()
        .take_while(|line| !line.is_empty())
        .filter(|line| line.contains("Open Font License"))
        .count();
    assert_eq!(
        fonts, 2,
        "the two fonts of the window are under the Open Font License"
    );
}
