//! What the installers, the package tools and the application menus say about
//! Baegun. The bundler fills these from `tauri.conf.json`, and where a field is
//! missing it writes a placeholder or nothing, without saying so.

use serde_json::Value;

const CONFIG: &str = include_str!("../tauri.conf.json");
// The file the packages ship as their licence; compiling this proves it exists.
const _: &str = include_str!("../../LICENSE");

#[test]
fn linux_packages_carry_a_description() {
    let bundle = config()["bundle"].clone();

    let short = text(&bundle["shortDescription"], "bundle.shortDescription");
    assert!(
        !short.trim().is_empty(),
        "the short description is the summary that package tools show"
    );

    // Debian shows "(none)" for a missing long description.
    let long = text(&bundle["longDescription"], "bundle.longDescription");
    assert!(
        !long.trim().is_empty(),
        "without a long description, Debian packages say (none)"
    );
    assert_eq!(
        text(&bundle["homepage"], "bundle.homepage"),
        "https://github.com/L-K-M/Baegun"
    );
}

#[test]
fn linux_packages_carry_the_licence() {
    let config = config();
    let files = config["bundle"]["linux"]["deb"]["files"]
        .as_object()
        .expect("bundle.linux.deb.files is missing");

    // Debian policy asks every package for /usr/share/doc/<package>/copyright.
    let copyright = files
        .keys()
        .find(|path| path.ends_with("/copyright"))
        .expect("the Debian package ships no copyright file");
    assert!(copyright.starts_with("/usr/share/doc/"), "{copyright}");

    let source = files[copyright]
        .as_str()
        .expect("the path of the licence file");
    assert_eq!(
        source, "../LICENSE",
        "the packages ship the licence of the repository"
    );
}

#[test]
fn linux_menu_entries_have_a_category() {
    // The bundler turns bundle.category into the Categories line of the Linux
    // desktop entry. Without one, menus file Baegun under Lost & Found.
    let config = config();
    let category = text(&config["bundle"]["category"], "bundle.category");

    assert!(
        category.starts_with("public.app-category."),
        "the category names an application category: {category}"
    );
}

fn config() -> Value {
    serde_json::from_str(CONFIG).expect("tauri.conf.json is JSON")
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{field} is missing"))
}
