//! The user pages say where the data is, what the agent can ask about code and history, and what changed.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    let path = root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The pages this release changes.
const CHANGED: [&str; 6] = ["memory", "code", "settings", "commands", "providers", "decisions"];

fn markdown(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "adr" && n != "history") {
                markdown(&path, found);
            }
        } else if path.extension().is_some_and(|e| e == "md") {
            found.push(path);
        }
    }
}

/// The text of the backticked spans, outside code blocks.
fn spans(page: &str) -> Vec<String> {
    let mut fenced = false;
    let mut out = Vec::new();
    for line in page.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced {
            out.extend(line.split('`').skip(1).step_by(2).map(str::to_string));
        }
    }
    out
}

/// The lines under the first heading that holds `word`, up to the next heading of the same or a higher level.
fn section(page: &str, word: &str) -> String {
    let level = |l: &str| l.chars().take_while(|c| *c == '#').count();
    let mut lines = page.lines();
    let heading = lines
        .by_ref()
        .find(|l| level(l) > 0 && l.to_lowercase().contains(&word.to_lowercase()))
        .unwrap_or_else(|| panic!("no heading with {word:?}"));
    let depth = level(heading);
    lines.take_while(|l| level(l) == 0 || level(l) > depth).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_store_page_names_the_real_paths() {
    let folder = Path::new("p");
    let paths = teff_store::StorePaths::at(folder.join(".teff").join("state"));
    let shown = |path: PathBuf| path.strip_prefix(folder).unwrap().to_string_lossy().replace('\\', "/");
    let real = [
        shown(paths.state().to_path_buf()),
        shown(paths.memory_db()),
        shown(paths.code_db()),
        shown(paths.handoffs()),
        shown(paths.blobs()),
    ];
    let page = read("docs/memory.md");
    for word in [".teff/state", "memory.teffdb", "code.teffdb", "handoffs", "blobs", ".teff/.gitignore"] {
        assert!(page.contains(word), "docs/memory.md does not name {word}");
    }
    for span in spans(&page) {
        let path = span.trim_start_matches("<project>/").trim_end_matches('/');
        if path.starts_with(".teff/state") || path.ends_with(".teffdb") {
            assert!(
                real.iter().any(|r| r == path || r.ends_with(&format!("/{path}"))),
                "docs/memory.md names {span}, which the store does not have: {real:?}"
            );
        }
    }
}

#[test]
fn no_page_names_the_library_folder_or_relink() {
    let mut pages = Vec::new();
    markdown(&root().join("docs"), &mut pages);
    for path in pages {
        let text = fs::read_to_string(&path).unwrap();
        for gone in ["~/.teff/library", "library folder", "relink"] {
            assert!(!text.contains(gone), "{} still says {gone:?}", path.display());
        }
    }
}

/// The operations of the `code` tool, from its schema.
fn verbs() -> Vec<String> {
    let source = read("crates/teff-core/src/code_tool/mod.rs");
    let (_, rest) = source.split_once("\"op\": {\"type\": \"string\", \"enum\": [").expect("the schema lists the operations");
    let (list, _) = rest.split_once(']').unwrap();
    list.split(',').map(|v| v.trim().trim_matches('"').to_string()).collect()
}

#[test]
fn every_code_verb_is_on_the_page() {
    let page = read("docs/code.md");
    let table = section(&page, "verb");
    let listed: Vec<String> = table
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .flat_map(|row| {
            let cell = row.split(" |").next().unwrap_or("");
            cell.split(", ")
                .map(|v| v.trim_matches('`').split_whitespace().next().unwrap_or("").to_string())
                .collect::<Vec<_>>()
        })
        .collect();
    let verbs = verbs();
    for verb in &verbs {
        assert!(listed.contains(verb), "the verb table has no row for {verb}: {listed:?}");
    }
    for verb in &listed {
        assert!(verbs.contains(verb), "the page lists {verb}, which the tool does not take");
    }
    for word in ["view", "worktree", "extracted", "inferred", "[index.history]", "[history.reasons]"] {
        assert!(page.contains(word), "docs/code.md does not explain {word}");
    }
    assert!(read("docs/README.md").contains("code.md"), "docs/README.md does not link the page");
}

#[test]
fn every_new_key_is_in_settings() {
    let page = read("docs/settings.md");
    for (key, default) in [
        ("index.history.on", "[\"start\", \"commit\", \"merge\", \"checkout\", \"push\", \"idle\"]"),
        ("history.reasons.model", "\"decision\""),
        ("history.reasons.backfill", "false"),
        ("history.reasons.backfill_tokens", "20000"),
        ("judge.decide_per_turn", "3"),
    ] {
        let row = page
            .lines()
            .find(|l| l.starts_with(&format!("| {key} |")))
            .unwrap_or_else(|| panic!("docs/settings.md has no row for {key}"));
        let cell = row.split(" | ").nth(2).unwrap_or("");
        assert_eq!(cell, default, "the default of {key}");
    }
}

#[test]
fn id_kinds_match_the_reader() {
    let page = read("docs/memory.md");
    let ids = section(&page, "Ids and links");
    let kinds =
        ["mem", "dec", "turn", "run", "msg", "learn", "adr", "md", "commit", "sym", "b", "f", "src", "tag", "agent"];
    let named: Vec<String> = spans(&ids).into_iter().filter(|s| s.contains(':')).collect();
    for kind in kinds {
        assert!(named.iter().any(|s| s.starts_with(&format!("{kind}:"))), "no example of {kind}: in {named:?}");
    }
    // The kinds the reader of `memory/ids.rs` takes: its examples must read.
    for kind in ["mem", "dec", "turn", "run", "msg", "learn", "adr", "md", "commit", "sym"] {
        let readable = named
            .iter()
            .filter(|s| s.starts_with(&format!("{kind}:")) && !s.contains('<'))
            .any(|s| teff_core::memory::ids::parse(s).is_some());
        assert!(readable, "no example of {kind}: on the page is an id teff reads");
    }
}

#[test]
fn commands_page_matches() {
    let page = read("docs/commands.md");
    for words in [
        "teff projects list",
        "teff projects rm",
        "--data",
        "teff projects export",
        "teff run",
        "teff provider list",
        "teff provider decisions",
        "--set",
    ] {
        assert!(page.contains(words), "docs/commands.md does not say {words:?}");
    }
    assert!(page.contains("exit code 4") || page.contains("exits with code 4"), "exit code 4 is not named");
    for old in ["| `/clear`", "| `/exit`", "| `/usage`", "| `/provider`"] {
        assert!(!page.contains(old), "docs/commands.md still lists an old name: {old}");
    }
}

fn sources(dir: &Path, out: &mut String) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push_str(&fs::read_to_string(&path).unwrap());
        }
    }
}

#[test]
fn quoted_sentences_exist_in_the_code() {
    let mut code = String::new();
    for entry in fs::read_dir(root().join("crates")).unwrap().flatten() {
        sources(&entry.path().join("src"), &mut code);
    }
    // A literal continued over two lines reads as one, and an escaped quote as a quote.
    let joined: String = code
        .split("\\\n")
        .enumerate()
        .map(|(i, part)| if i == 0 { part } else { part.trim_start() })
        .collect();
    let code = joined.replace("\\\"", "\"");
    for name in CHANGED {
        let page = read(&format!("docs/{name}.md"));
        let quoted = page.split('"').skip(1).step_by(2).map(str::to_string).chain(spans(&page));
        for sentence in quoted {
            if sentence.contains('\n') || sentence.split_whitespace().count() < 4 || !sentence.ends_with(['.', '?', '!']) {
                continue;
            }
            // Words in braces or angle brackets are filled in at run time.
            let fixed = sentence
                .split(['{', '<'])
                .map(|part| part.rsplit(['}', '>']).next().unwrap_or(""))
                .map(str::trim);
            for part in fixed.filter(|p| p.len() >= 8) {
                assert!(code.contains(part), "docs/{name}.md quotes {sentence:?}; the product has no {part:?}");
            }
        }
    }
}
