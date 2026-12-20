//! 44-13c: the repository names `laya` and `local.judge` nowhere outside the stored names and the exempt paths.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{stderr, stdout};

// The migrations and the 0.1.0 fixture stay until 49-01; the rest is history or workflow.
const EXEMPT_DIRS: [&str; 5] = [
    "crates/teff-store/src/migrations/",
    "crates/teff/tests/fixtures/home-0.1.0/",
    "benchmarks/live/results/",
    "benchmarks/memory/",
    "docs/adr/",
];
// The three stored names and the quoted stored tier value.
const STORED: [&str; 4] = ["laya_answers", "laya_difficulty", "\"laya\"", "'laya'"];
const ROOT_DOCS: [&str; 4] = ["README.md", "CONTRIBUTING.md", "SECURITY.md", "CODE_OF_CONDUCT.md"];

struct Entry {
    rel: String,
    path: PathBuf,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn walk(dir: &Path, rel: &str, found: &mut Vec<Entry>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "target" || name == ".git" {
            continue;
        }
        let child = format!("{rel}/{name}");
        if EXEMPT_DIRS.iter().any(|d| format!("{child}/").starts_with(d)) {
            continue;
        }
        found.push(Entry { rel: child.clone(), path: path.clone() });
        if path.is_dir() {
            walk(&path, &child, found);
        }
    }
}

/// The frozen test files of phases 44 and 49 (`crates/*/tests/44_*.rs`, `49_*.rs`, `54_34_reduction.rs`, `crates/teff/src/tests44/*`) and the old-name table `config/renamed.rs`: they name the words they ban.
fn frozen_test(e: &Entry) -> bool {
    let name = e.path.file_name().unwrap().to_string_lossy().into_owned();
    ((name.starts_with("44_") || name.starts_with("49_") || name == "54_34_reduction.rs") && name.ends_with(".rs") && e.rel.contains("/tests/")) || e.rel.contains("/tests44/") || e.rel.ends_with("config/renamed.rs")
}

/// Every path under the scan roots: `crates/`, `benchmarks/`, `docs/` and the root documents.
fn scan_roots() -> Vec<Entry> {
    let root = repo_root();
    let mut found = Vec::new();
    for top in ["crates", "benchmarks", "docs"] {
        walk(&root.join(top), top, &mut found);
    }
    for doc in ROOT_DOCS {
        found.push(Entry { rel: doc.to_string(), path: root.join(doc) });
    }
    found.retain(|e| !frozen_test(e));
    found
}

/// `(files read, "path:line: text" for each line holding a needle)`.
fn lines_with(entries: &[Entry], holds: impl Fn(&str) -> bool) -> (usize, Vec<String>) {
    let (mut read, mut hits) = (0, Vec::new());
    for e in entries.iter().filter(|e| e.path.is_file()) {
        let Ok(text) = std::fs::read_to_string(&e.path) else { continue };
        read += 1;
        for (n, line) in text.lines().enumerate() {
            if holds(line) {
                hits.push(format!("{}:{}: {}", e.rel, n + 1, line.trim()));
            }
        }
    }
    (read, hits)
}

fn show(hits: &[String]) -> String {
    format!("{} hits (the frozen tests of phase 44 are exempt), first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"))
}

#[test]
fn repo_has_no_laya_outside_the_stored_names() {
    let entries = scan_roots();
    let (read, hits) = lines_with(&entries, |l| l.to_lowercase().contains("laya") && !STORED.iter().any(|s| l.contains(s)));
    assert!(read > 300, "the scan read only {read} files");
    let named: Vec<String> = entries.iter().filter(|e| e.path.file_name().unwrap().to_string_lossy().to_lowercase().contains("laya")).map(|e| format!("{}: the name says laya", e.rel)).collect();
    assert!(named.is_empty(), "{}", show(&named));
    assert!(hits.is_empty(), "{}", show(&hits));
}

#[test]
fn repo_has_no_local_judge_setting() {
    let entries = scan_roots();
    let (_, hits) = lines_with(&entries, |l| ["local.judge", "config.local", "[local]"].iter().any(|n| l.contains(n)));
    assert!(hits.is_empty(), "{}", show(&hits));
}

fn teff(args: &[&str], home: &Path, cwd: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.args(args).current_dir(cwd).stdin(Stdio::null());
    cmd.env("TEFF_HOME", home);
    cmd.env("HOME", home.join("user")).env("USERPROFILE", home.join("user"));
    cmd.output().expect("execute teff")
}

#[test]
fn schema_help_and_status_have_no_laya() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    for args in [
        &["config"][..],
        &["config", "--origin"][..],
        &["--help"][..],
        &["setup", "--help"][..],
        &["doctor", "--help"][..],
        &["provider", "--help"][..],
        &["gate", "--help"][..],
    ] {
        let out = teff(args, &home, &cwd);
        let text = stdout(&out);
        assert!(out.status.success(), "teff {} failed: {}", args.join(" "), stderr(&out));
        assert!(!text.is_empty(), "teff {} printed nothing", args.join(" "));
        let lower = text.to_lowercase();
        assert!(!lower.contains("laya"), "laya in `teff {}`:\n{text}", args.join(" "));
        assert!(!lower.contains("local.judge"), "local.judge in `teff {}`:\n{text}", args.join(" "));
    }
}

#[test]
fn settings_doc_is_clean() {
    let text = std::fs::read_to_string(repo_root().join("docs/settings.md")).expect("docs/settings.md");
    for (n, line) in text.lines().enumerate() {
        assert!(!line.to_lowercase().contains("laya"), "docs/settings.md:{}: {line}", n + 1);
        assert!(!line.contains("local."), "docs/settings.md:{}: {line}", n + 1);
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read fixture dir").flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

#[test]
fn old_home_still_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/home-0.1.0"), &home);
    let text = stdout(&teff(&["doctor"], &home, &cwd));
    let rows: Vec<Vec<&str>> = text.lines().map(|l| l.split_whitespace().collect()).collect();
    for row in rows.iter().filter(|r| r.first() == Some(&"fail")) {
        let line = row.join(" ").to_lowercase();
        assert!(!["config", "local", "laya"].iter().any(|w| line.contains(w)), "a failure line caused by the old settings:\n{text}");
    }
    assert!(rows.iter().any(|r| r.first() == Some(&"ok") && r.get(1) == Some(&"config.toml")), "config.toml did not load:\n{text}");
}
