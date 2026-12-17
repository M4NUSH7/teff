//! The user pages describe the full screen: its keys, its controls, background commands and the activity panel.

use std::fs;
use std::path::Path;

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The keys `/help keys` lists, read from the source: the first string of each row of its table.
fn bound_keys() -> Vec<String> {
    let source = read("crates/teff-core/src/commands/builtin.rs");
    let (_, rest) = source.split_once("const KEYS:").expect("builtin.rs holds the key table");
    let (_, rows) = rest.split_once("= [").expect("the table starts");
    let (rows, _) = rows.split_once("];").expect("the table ends");
    rows.split("(\"").skip(1).filter_map(|row| row.split_once('"')).map(|(key, _)| key.to_owned()).collect()
}

/// The commands the `/` list shows, read from the source: each row starts with its name and whether it is listed.
fn listed_commands() -> Vec<String> {
    let source = read("crates/teff-core/src/commands/primaries.rs");
    source
        .split("    Primary {\n        name: \"")
        .skip(1)
        .filter_map(|row| {
            let (name, rest) = row.split_once('"')?;
            let (_, listed) = rest.split_once("listed: ")?;
            listed.starts_with("true").then(|| format!("/{name}"))
        })
        .collect()
}

/// The words that are missing from `text`, ignoring case.
fn missing<'a>(text: &str, words: &[&'a str]) -> Vec<&'a str> {
    let text = text.to_lowercase();
    words.iter().copied().filter(|word| !text.contains(&word.to_lowercase())).collect()
}

#[test]
fn commands_page_lists_every_bound_key() {
    let keys = bound_keys();
    assert!(keys.len() >= 9, "the key table was not read: {keys:?}");
    let page = read("docs/commands.md");
    let absent: Vec<&String> = keys.iter().filter(|key| !page.contains(&format!("\n| `{key}` |"))).collect();
    assert!(absent.is_empty(), "docs/commands.md has no table row for these keys: {absent:?}");
}

#[test]
fn settings_page_explains_the_controls() {
    let absent = missing(&read("docs/settings.md"), &["toggle", "slider", "recommended", "config.toml", "workflow.toml"]);
    assert!(absent.is_empty(), "docs/settings.md does not say: {absent:?}");
}

#[test]
fn background_commands_are_documented() {
    let page = read("docs/commands.md");
    assert!(page.contains(" &`"), "docs/commands.md shows a command that ends in `&`");
    let absent = missing(&page, &["background", "stop"]);
    assert!(absent.is_empty(), "docs/commands.md does not say: {absent:?}");
}

#[test]
fn agents_page_names_the_three_tabs() {
    let absent = missing(&read("docs/agents.md"), &["Subagents", "Shell", "Sessions", "ctrl+t"]);
    assert!(absent.is_empty(), "docs/agents.md does not say: {absent:?}");
}

#[test]
fn commands_page_lists_the_sixteen() {
    let listed = listed_commands();
    assert_eq!(listed.len(), 17, "{listed:?}");
    let page = read("docs/commands.md");
    let absent: Vec<&String> = listed.iter().filter(|name| !page.contains(&format!("\n## {name}\n")) || !page.contains(&format!("\n| `{name}` |"))).collect();
    assert!(absent.is_empty(), "docs/commands.md has no section or no table row for these commands: {absent:?}");
}
