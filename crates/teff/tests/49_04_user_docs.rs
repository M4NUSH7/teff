//! 49-04: the five user pages exist and are indexed, the README install section is current, and every key, command and link they name is real.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use common::{run_teff, stderr};
use teff_core::config::schema::{Registry, path_matches};

/// The pages this release adds under `docs/`.
const PAGES: [&str; 5] = ["providers.md", "decisions.md", "agents.md", "workflows.md", "memory.md"];
/// The generated pages the index must also link.
const GENERATED: [&str; 2] = ["commands.md", "settings.md"];
const PUBLIC_REPO: &str = "https://github.com/M4NUSH7/teff";
/// The longest a new page may be.
const MAX_LINES: usize = 150;

/// A dotted word that ends in one of these is a file name or a host name, not a key.
const NOT_KEY_ENDINGS: [&str; 20] = [
    "toml", "json", "jsonl", "db", "md", "rs", "txt", "yml", "yaml", "lock", "bak", "csv", "exe", "sh", "ps1", "com", "org", "io", "net", "dev",
];
/// Dotted words of prose that are not keys.
const NOT_KEYS: [&str; 2] = ["crates.io", "docs.rs"];
/// A key each page must name, from what the page is for.
const REQUIRED_KEYS: [(&str, &str); 5] = [
    ("decisions.md", "judge.mode"),
    ("decisions.md", "judge.source"),
    ("workflows.md", "workflow.kernel.enabled"),
    ("workflows.md", "workflow.profile"),
    ("memory.md", "memory.mode"),
];
/// A command each page set must name.
const REQUIRED_COMMANDS: [&str; 3] = ["provider", "agents", "run"];

/// Names of coding-agent tools that no page or README line may hold.
const AGENT_TOOLS: [&str; 3] = ["opencode", ".claude", ".cursor"];
/// Names of private workflow folders that no page or README line may hold.
const WORKFLOW_FOLDERS: [&str; 5] = [".bld", ".memory", ".orca", ".scratch", ".public"];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The five pages as `(file name, text)`; a missing page fails the test.
fn pages() -> Vec<(&'static str, String)> {
    PAGES.iter().map(|page| (*page, read(&format!("docs/{page}")))).collect()
}

/// The five pages and the README as `(path, text)`.
fn pages_and_readme() -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = pages().into_iter().map(|(page, text)| (format!("docs/{page}"), text)).collect();
    all.push(("README.md".to_string(), read("README.md")));
    all
}

/// The inline code spans and the lines inside fenced blocks of a Markdown text.
fn code(text: &str) -> (Vec<String>, Vec<String>) {
    let (mut spans, mut fenced, mut inside) = (Vec::new(), Vec::new(), false);
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            inside = !inside;
        } else if inside {
            fenced.push(line.trim().to_string());
        } else {
            spans.extend(line.split('`').skip(1).step_by(2).map(str::to_string));
        }
    }
    (spans, fenced)
}

/// The key a span names, with each `<placeholder>` segment written as `*`; `None` for a span that is not one dotted word.
fn dotted_key(span: &str) -> Option<String> {
    let span = span.trim();
    let segments: Vec<&str> = span.split('.').collect();
    let last = *segments.last()?;
    if segments.len() < 2 || NOT_KEYS.contains(&span) || NOT_KEY_ENDINGS.contains(&last) || last.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let name = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '*'));
    let placeholder = |s: &str| s.len() > 2 && s.starts_with('<') && s.ends_with('>') && s[1..s.len() - 1].chars().all(|c| c.is_ascii_lowercase() || matches!(c, '_' | '-'));
    if !segments[0].starts_with(|c: char| c.is_ascii_lowercase()) || !segments.iter().enumerate().all(|(i, s)| name(*s) || (i > 0 && placeholder(*s))) {
        return None;
    }
    let wild: Vec<&str> = segments.iter().map(|s| if placeholder(*s) { "*" } else { *s }).collect();
    Some(wild.join("."))
}

/// Whether the registry has the key, or a key the wildcard segments stand for.
fn in_registry(key: &str) -> bool {
    let registry = Registry::shared();
    registry.get(key).is_some() || registry.all().iter().any(|row| path_matches(key, row.path))
}

/// The command word after `teff` at the start of a code span or a fenced line; `None` for a prompt, a flag or a placeholder.
fn subcommand(code: &str) -> Option<String> {
    let code = code.trim().trim_start_matches("$ ");
    let word = code.strip_prefix("teff ")?.split_whitespace().next()?;
    let plain = word.starts_with(|c: char| c.is_ascii_lowercase()) && word.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    plain.then(|| word.to_string())
}

/// The targets of the Markdown links of a text, up to the first space.
fn link_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("](") {
        rest = &rest[at + 2..];
        let end = rest.find(')').unwrap_or(rest.len());
        targets.push(rest[..end].split_whitespace().next().unwrap_or("").to_string());
        rest = &rest[end..];
    }
    targets
}

/// Whether a line holds a drive-letter path such as a letter, a colon and a slash.
fn has_drive_path(line: &str) -> bool {
    let c: Vec<char> = line.chars().collect();
    (0..c.len().saturating_sub(2)).any(|i| c[i].is_ascii_alphabetic() && c[i + 1] == ':' && matches!(c[i + 2], '\\' | '/') && (i == 0 || !c[i - 1].is_alphanumeric()))
}

#[test]
fn pages_exist_and_are_indexed() {
    let missing: Vec<&str> = PAGES.iter().copied().filter(|page| !root().join("docs").join(page).is_file()).collect();
    assert!(missing.is_empty(), "pages missing under docs/: {missing:?}");
    let index = read("docs/README.md");
    let unlinked: Vec<&str> = PAGES.iter().chain(GENERATED.iter()).copied().filter(|page| !index.contains(&format!("]({page})"))).collect();
    assert!(unlinked.is_empty(), "docs/README.md does not link: {unlinked:?}");
}

#[test]
fn readme_install_is_current() {
    let readme = read("README.md");
    assert!(!readme.contains("<repo>"), "the install section still has the <repo> placeholder");
    assert!(readme.contains(PUBLIC_REPO), "the README does not name {PUBLIC_REPO}");
    assert!(readme.contains("macOS arm64"), "the README does not name the macOS target");
    assert!(!readme.to_lowercase().contains("no macos build"), "the README still says there is no macOS build");
}

#[test]
fn dotted_keys_exist() {
    let mut missing = Vec::new();
    let mut named: BTreeSet<(String, String)> = BTreeSet::new();
    for (page, text) in pages() {
        for span in code(&text).0 {
            let Some(key) = dotted_key(&span) else { continue };
            named.insert((page.to_string(), span.trim().to_string()));
            if !in_registry(&key) {
                missing.push(format!("{page}: {}", span.trim()));
            }
        }
    }
    assert!(missing.is_empty(), "keys that are not in the registry:\n{}", missing.join("\n"));
    for (page, key) in REQUIRED_KEYS {
        assert!(named.contains(&(page.to_string(), key.to_string())), "docs/{page} does not name `{key}`");
    }
}

#[test]
fn subcommands_exist() {
    let mut words = BTreeSet::new();
    for (_, text) in pages_and_readme() {
        let (spans, fenced) = code(&text);
        words.extend(spans.iter().chain(fenced.iter()).filter_map(|c| subcommand(c)));
    }
    for required in REQUIRED_COMMANDS {
        assert!(words.contains(required), "no page names `teff {required}`: {words:?}");
    }
    let home = tempfile::tempdir().expect("tempdir");
    let failed: Vec<String> = words
        .iter()
        .filter_map(|word| {
            let out = run_teff(&[word.as_str(), "--help"], home.path(), &[]);
            (out.status.code() != Some(0)).then(|| format!("teff {word} --help: {}", stderr(&out).trim()))
        })
        .collect();
    assert!(failed.is_empty(), "commands the binary does not accept:\n{}", failed.join("\n"));
}

#[test]
fn links_resolve() {
    let docs = root().join("docs");
    let mut files: Vec<PathBuf> = fs::read_dir(&docs).expect("read docs/").flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
    files.push(root().join("README.md"));
    for page in PAGES {
        assert!(files.contains(&docs.join(page)), "docs/{page} does not exist");
    }
    let mut broken = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        for target in link_targets(&text) {
            let path = target.split(['#', '?']).next().unwrap_or("");
            if path.is_empty() || ["http://", "https://", "mailto:"].iter().any(|scheme| path.starts_with(scheme)) {
                continue;
            }
            if !file.parent().unwrap_or(&docs).join(path).exists() {
                broken.push(format!("{}: {target}", file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())));
            }
        }
    }
    assert!(broken.is_empty(), "links that point nowhere:\n{}", broken.join("\n"));
}

#[test]
fn pages_are_short() {
    let long: Vec<String> = pages().into_iter().filter(|(_, text)| text.lines().count() > MAX_LINES).map(|(page, text)| format!("docs/{page}: {} lines", text.lines().count())).collect();
    assert!(long.is_empty(), "pages over {MAX_LINES} lines:\n{}", long.join("\n"));
}

#[test]
fn no_forbidden_words() {
    let mut hits = Vec::new();
    for (path, text) in pages_and_readme() {
        for (n, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            for word in AGENT_TOOLS.iter().chain(WORKFLOW_FOLDERS.iter()) {
                if lower.contains(word) {
                    hits.push(format!("{path}:{}: {word}", n + 1));
                }
            }
            if has_drive_path(line) {
                hits.push(format!("{path}:{}: a drive-letter path", n + 1));
            }
        }
    }
    assert!(hits.is_empty(), "words that do not belong in a public page:\n{}", hits.join("\n"));
}
