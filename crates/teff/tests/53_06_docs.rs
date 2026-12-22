//! The user pages say what the full screen does: commands, keys, error words, RTK updates, the release page.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    let path = root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The text with every run of white space made one space, so a wrapped sentence still matches.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

/// The number of leading `#` of a heading line, 0 for any other line.
fn level(line: &str) -> usize {
    if line.starts_with('#') { line.chars().take_while(|c| *c == '#').count() } else { 0 }
}

/// The first heading `wanted` accepts and the lines under it up to the next heading of the same or a higher level.
fn section(page: &str, wanted: impl Fn(&str) -> bool) -> Option<(String, String)> {
    let mut lines = page.lines();
    let heading = lines.by_ref().find(|line| level(line) > 0 && wanted(line))?;
    let depth = level(heading);
    let body: Vec<&str> = lines.take_while(|line| level(line) == 0 || level(line) > depth).collect();
    Some((heading.to_owned(), body.join("\n")))
}

/// The `what` of each row of the state table that tells of something that went wrong, cut at the `{}` words that the screen fills in.
const ERRORS: &[(&str, &[&str])] = &[
    ("Refused by a rule", &["Not run:"]),
    ("Refused, no plan yet", &["Not changed:"]),
    ("Denied by you", &["Not run:"]),
    ("Failed command", &["exit"]),
    ("Stopped by you", &["You stopped this answer"]),
    ("Timed out", &["Stopped after"]),
    ("Paused by a limit", &["Paused until", "Paused for"]),
    ("Budget reached", &["Paused: this run has used its budget"]),
    ("Empty answer", &["The model sent an empty answer"]),
    ("Lost connection", &["The connection broke while the answer came in"]),
    ("Wrong key", &["refused the key"]),
    ("Server fault", &["has a problem"]),
    ("Request refused", &["refused the request"]),
    ("Used up", &["Your", "allowance is used up"]),
    ("Context full", &["The conversation is too long for this model"]),
    ("Handoff failed", &["The handoff was not written"]),
    ("Not saved", &["was not changed"]),
];

#[test]
fn every_command_is_documented() {
    let mut commands = listed_commands();
    assert!(commands.len() >= 16, "the command table was not read: {commands:?}");
    if !commands.iter().any(|name| name == "/rename") {
        commands.push("/rename".to_owned());
    }
    let page = read("docs/commands.md");
    let absent: Vec<&String> =
        commands.iter().filter(|name| !page.contains(&format!("\n## {name}\n")) || !page.contains(&format!("\n| `{name}` |"))).collect();
    assert!(absent.is_empty(), "docs/commands.md has no section or no table row for these commands: {absent:?}");
}

#[test]
fn every_key_is_documented() {
    let mut keys = bound_keys();
    assert!(keys.len() >= 15, "the key table was not read: {keys:?}");
    for key in ["PageUp and PageDown", "Home and End", "mouse wheel", "shift + mouse", "ctrl+o"] {
        if !keys.iter().any(|known| known == key) {
            keys.push(key.to_owned());
        }
    }
    let page = read("docs/commands.md");
    let absent: Vec<&String> = keys.iter().filter(|key| !page.contains(&format!("\n| `{key}` |"))).collect();
    assert!(absent.is_empty(), "docs/commands.md has no table row for these keys: {absent:?}");
}

#[test]
fn every_error_is_documented() {
    let page = read("docs/commands.md");
    let found = section(&page, |line| line.to_lowercase().contains("when something goes wrong"));
    assert!(found.is_some(), "docs/commands.md has no part named `When something goes wrong`");
    let (_, body) = found.unwrap_or_default();
    let body = flat(&body);
    let absent: Vec<&str> = ERRORS
        .iter()
        .filter(|(_, words)| words.iter().any(|word| !body.contains(word)))
        .map(|(state, _)| *state)
        .collect();
    assert!(absent.is_empty(), "`When something goes wrong` does not carry the words of these states: {absent:?}");
}
