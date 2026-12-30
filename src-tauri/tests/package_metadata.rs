//! What the installers, the package tools and the application menus say about
//! Baegun. The bundler fills most of this from `tauri.conf.json` and writes a
//! placeholder where a field is missing, without saying so.

use serde_json::Value;

const CONFIG: &str = include_str!("../tauri.conf.json");
const DESKTOP_TEMPLATE: &str = include_str!("../linux/desktop-file.hbs");
const CARGO_MANIFEST: &str = include_str!("../Cargo.toml");

#[test]
fn linux_packages_carry_a_description() {
    let bundle = &config()["bundle"];

    let short = text(&bundle["shortDescription"], "bundle.shortDescription");
    assert!(
        !short.trim().is_empty(),
        "the short description is what package tools show as the summary"
    );

    // Debian shows "(none)" for a missing long description, and each line of
    // it has to start without a space for the bundler to indent it.
    let long = text(&bundle["longDescription"], "bundle.longDescription");
    assert!(
        !long.trim().is_empty(),
        "without a long description, Debian packages say (none)"
    );
    for line in long.lines() {
        assert!(
            !line.starts_with(' '),
            "every line of bundle.longDescription must start without a space: {line:?}"
        );
        assert!(
            !line.trim().is_empty(),
            "no empty lines in bundle.longDescription"
        );
    }
    assert_eq!(
        text(&bundle["homepage"], "bundle.homepage"),
        "https://github.com/L-K-M/Baegun"
    );
}

#[test]
fn linux_desktop_entry_has_a_category_and_the_class_of_its_window() {
    let categories = value(DESKTOP_TEMPLATE, "Categories");
    assert!(
        !categories.is_empty(),
        "without a category, menus file Baegun under Lost & Found"
    );
    assert!(
        categories.ends_with(';'),
        "the list of categories ends with a semicolon"
    );

    // A task bar matches a window to its entry by this name. The window
    // reports the name of its binary, which is the name of the package.
    let binary = CARGO_MANIFEST
        .lines()
        .find_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        .expect("the name of the binary is in Cargo.toml");
    assert_eq!(value(DESKTOP_TEMPLATE, "StartupWMClass"), binary);

    for line in DESKTOP_TEMPLATE.lines() {
        assert!(
            !line.trim().is_empty(),
            "an empty line ends the desktop entry; nothing after it is read"
        );
    }
}

fn config() -> Value {
    serde_json::from_str(CONFIG).expect("tauri.conf.json is JSON")
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{field} is missing"))
}

/// The value of `Key=` in a desktop entry.
fn value<'a>(entry: &'a str, key: &str) -> &'a str {
    let prefix = format!("{key}=");
    entry
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("{key}= is missing from the desktop entry"))
}
