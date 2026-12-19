//! 49-01f: the old `[local]` table, its old judge value and `[agents.name]` tables are refused with the replacement and rewritten by `renamed::rewrite`.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::path::{Path, PathBuf};

use config_common::Env;
use teff_core::agents::{self, ReturnShape};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// Every `file:line: text` under `src/<dirs>` whose line `holds` a needle; `renamed.rs` is skipped.
fn source_hits(dirs: &[&str], holds: impl Fn(&str) -> bool) -> (usize, Vec<String>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in dirs {
        rust_files(&root.join("src").join(dir), &mut files);
    }
    let mut hits = Vec::new();
    for file in &files {
        if file.file_name().is_some_and(|n| n == "renamed.rs") {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            if holds(line) {
                hits.push(format!("{}:{}: {}", file.strip_prefix(root).unwrap().display(), n + 1, line.trim()));
            }
        }
    }
    (files.len(), hits)
}

#[test]
fn agent_defs_reader_is_gone() {
    let (scanned, hits) = source_hits(&[""], |line| line.contains("agent_defs"));
    assert!(scanned > 100, "the scan found only {scanned} files");
    assert!(hits.is_empty(), "{} readers left:\n{}", hits.len(), hits.join("\n"));
}

#[test]
fn agent_files_still_resolve() {
    let env = Env::new();
    env.write_home("agents/worker.fresh.toml", "description = \"from the file\"\nslash = true\nreturns = \"text\"\n");
    let (settings, _) = env.load();
    let fresh = agents::resolve("fresh", &settings).unwrap();
    assert_eq!(fresh.description, "from the file");
    assert!(fresh.slash, "the file-only keys reach resolve");
    assert_eq!(fresh.returns, ReturnShape::Text);
}

#[test]
fn no_local_or_laya_in_loader_code() {
    let (scanned, hits) = source_hits(&["config", "agents"], |line| line.contains("[local]") || line.to_lowercase().contains("laya"));
    assert!(scanned > 20, "the scan found only {scanned} files");
    assert!(hits.is_empty(), "{} old names in loader code:\n{}", hits.len(), hits.join("\n"));
}
