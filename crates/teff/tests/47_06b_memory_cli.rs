//! `teff memory ask|failures|backfill` and the eval commands: the printed text, the JSON keys and the exit codes (47-06b).

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::config::RecallWeights;
use teff_core::memory::recall::RecallIndex;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
use teff_core::session;
use teff_store::{Db, TeffHome, new_id, now_ms};

const QUESTION: &str = "why is the login lookup cached";
const FALLBACK: &str = "decisions: none configured (rule fallback)";

struct Sandbox {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        Sandbox { home: tempfile::tempdir().expect("home"), project: tempfile::tempdir().expect("project") }
    }

    /// Runs teff with a cleared environment so no provider key reaches it.
    fn teff(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        cmd.env_clear();
        for keep in ["PATH", "SystemRoot", "TMP", "TEMP"] {
            if let Some(v) = std::env::var_os(keep) {
                cmd.env(keep, v);
            }
        }
        cmd.arg("memory")
            .args(args)
            .env("TEFF_HOME", self.home.path())
            .env("HOME", self.home.path().join("user"))
            .env("USERPROFILE", self.home.path().join("user"))
            .current_dir(self.project.path())
            .stdin(Stdio::null())
            .output()
            .expect("run teff")
    }

    /// The project's database, opened the way the command opens it; drop it before running teff.
    fn db(&self) -> Arc<Db> {
        let prepared = session::prepare_in(TeffHome::at(self.home.path()), self.project.path()).expect("prepare");
        Arc::new(Db::open(&prepared.folder.join("teff.db")).expect("db"))
    }

    /// Three memories, one about the login lookup, and their recall rows; returns the id of the first.
    fn seed_memories(&self) -> String {
        let db = self.db();
        let store = MemoryStore::new(db.clone());
        let first = store.insert(&NewMemory::new("The login lookup is cached per session", MemoryType::Fact)).expect("insert").id;
        store.insert(&NewMemory::new("Go files use tabs", MemoryType::Convention)).expect("insert");
        store.insert(&NewMemory::new("Releases are cut from the main branch", MemoryType::Fact)).expect("insert");
        RecallIndex::new(db.clone(), RecallWeights::default()).reindex(true).expect("reindex");
        db.flush().expect("flush");
        first
    }

    /// A failed `edit` on `src/login.rs` a moment ago.
    fn seed_failure(&self) {
        let db = self.db();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sessions (id, role, agent_name, mode, output_style, created_at, updated_at)
                 VALUES ('s1', 'orchestrator', NULL, 'auto', 'efficient', 0, 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, paths, error, detail, created_at)
                 VALUES (?1, 's1', 1, 1, 'tool', 'edit', ?2, 'exit 1: boom', NULL, ?3)",
                (new_id(), json!(["src/login.rs"]).to_string(), now_ms()),
            )?;
            Ok(())
        })
        .expect("seed failure");
        db.flush().expect("flush");
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json_of(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    let text = stdout(out);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("stdout is not one JSON value ({e}): {text}"))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=teff-test", "-c", "user.email=teff-test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn ask_prints_the_packet_for_a_seeded_project() {
    let s = Sandbox::new();
    let id = s.seed_memories();
    let out = s.teff(&["ask", QUESTION]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains(&format!("mem:{id}")), "the packet names the matching memory: {text}");
    assert!(text.contains("login lookup is cached"), "{text}");
    assert!(text.trim_end().ends_with(FALLBACK), "with no decision source the last line says so: {text}");
    let joined = s.teff(&["ask", "why", "is", "the", "login", "lookup", "cached"]);
    assert!(stdout(&joined).contains(&format!("mem:{id}")), "several words are one question");
}

#[test]
fn ask_prints_no_record_with_coverage() {
    let s = Sandbox::new();
    s.seed_memories();
    let out = s.teff(&["ask", "quuxblarg zzyzx plumbing"]);
    assert_eq!(out.status.code(), Some(0), "no record is not an error: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("no record"), "{text}");
    assert!(text.contains("Searched") && text.contains("candidates"), "the coverage line shows what was searched: {text}");
}

#[test]
fn ask_json_has_the_documented_keys() {
    let s = Sandbox::new();
    let id = s.seed_memories();
    let value = json_of(&s.teff(&["ask", "--json", QUESTION]));
    let object = value.as_object().expect("one object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["coverage", "items", "no_record"]);
    assert_eq!(value["no_record"], false);
    let items = value["items"].as_array().expect("items");
    let item = items.iter().find(|i| i["id"] == format!("mem:{id}").as_str()).expect("the matching memory is an item");
    for key in ["id", "date", "kind", "cite", "commit", "lines"] {
        assert!(item.get(key).is_some(), "an item has {key}: {item}");
    }
    assert!(item["lines"].is_array());
    for key in ["searched", "candidates", "passed"] {
        assert!(value["coverage"][key].is_u64(), "coverage has {key}: {value}");
    }
}

#[test]
fn ask_empty_question_exits_two() {
    let s = Sandbox::new();
    for args in [&["ask"][..], &["ask", "  "][..]] {
        let out = s.teff(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        assert!(stderr(&out).contains("teff memory ask: give a question"), "{}", stderr(&out));
    }
}

#[test]
fn ask_since_after_the_memories_prints_no_record() {
    let s = Sandbox::new();
    let id = s.seed_memories();
    let late = s.teff(&["ask", "--since", "2099-01-01", QUESTION]);
    assert_eq!(late.status.code(), Some(0), "stderr: {}", stderr(&late));
    assert!(stdout(&late).contains("no record"), "{}", stdout(&late));
    for early in ["2000-01-01", "946684800000"] {
        let out = s.teff(&["ask", "--since", early, QUESTION]);
        assert!(stdout(&out).contains(&format!("mem:{id}")), "--since {early} keeps the memory: {}", stdout(&out));
    }
}

#[test]
fn failures_lists_a_seeded_failure_and_none_otherwise() {
    let s = Sandbox::new();
    s.seed_failure();
    let out = s.teff(&["failures", "--path", "src/login.rs"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].ends_with(" edit src/login.rs: exit 1: boom"), "DATE TOOL PATH: ERROR: {text}");
    let date = lines[0].split(' ').next().unwrap_or_default();
    assert!(date.len() == 10 && date.chars().all(|c| c.is_ascii_digit() || c == '-'), "the line starts with a date: {text}");
    let empty = Sandbox::new();
    let none = empty.teff(&["failures", "--path", "src/login.rs"]);
    assert_eq!(none.status.code(), Some(0), "stderr: {}", stderr(&none));
    assert_eq!(stdout(&none).trim(), "none");
}

#[test]
fn failures_json_is_an_array() {
    let s = Sandbox::new();
    s.seed_failure();
    let rows = json_of(&s.teff(&["failures", "--path", "src/login.rs", "--json"]));
    let rows = rows.as_array().expect("an array");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0]["tool"].as_str(), rows[0]["path"].as_str(), rows[0]["error"].as_str()), (Some("edit"), Some("src/login.rs"), Some("exit 1: boom")));
    let empty = Sandbox::new();
    assert_eq!(json_of(&empty.teff(&["failures", "--path", "src/login.rs", "--json"])), json!([]));
}

#[test]
fn backfill_dry_run_reports_without_writing() {
    let s = Sandbox::new();
    let dir = s.project.path();
    git(dir, &["init", "-b", "main"]);
    for (file, subject) in [("a.txt", "Replace the local cache with a shared one"), ("b.txt", "Switch the parser to a streaming reader")] {
        std::fs::write(dir.join(file), subject).expect("write file");
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", subject]);
    }
    let found = |word: &str| stdout(&s.teff(&["find", "--kind", "memory", word]));
    let dry = s.teff(&["backfill", "--dry-run"]);
    assert_eq!(dry.status.code(), Some(0), "stderr: {}", stderr(&dry));
    assert!(stdout(&dry).contains("read 2, written 2, duplicates 0, skipped 0"), "{}", stdout(&dry));
    assert!(!found("cache").contains("mem:") && !found("streaming").contains("mem:"), "a dry run writes nothing");
    let real = s.teff(&["backfill"]);
    assert_eq!(real.status.code(), Some(0), "stderr: {}", stderr(&real));
    assert!(stdout(&real).contains("read 2, written 2, duplicates 0, skipped 0"), "{}", stdout(&real));
    let reindexed = s.teff(&["reindex"]);
    assert_eq!(reindexed.status.code(), Some(0), "stderr: {}", stderr(&reindexed));
    assert!(found("cache").contains("mem:"), "the first commit is now a memory: {}", found("cache"));
    assert!(found("streaming").contains("mem:"), "the second commit is now a memory");
}

#[test]
fn eval_commands_are_listed_and_reject_a_bad_tier() {
    let s = Sandbox::new();
    let help = s.teff(&["--help"]);
    assert_eq!(help.status.code(), Some(0), "stderr: {}", stderr(&help));
    let text = stdout(&help);
    for name in ["ask", "failures", "backfill", "eval-tier", "calibrate", "eval-scribe", "eval-inject"] {
        assert!(text.lines().any(|l| l.trim_start().starts_with(name)), "`teff memory --help` lists {name}: {text}");
    }
    let tier_help = stdout(&s.teff(&["eval-tier", "--help"]));
    for flag in ["--tier", "--stage", "--seed", "--size", "--questions", "--json"] {
        assert!(tier_help.contains(flag), "eval-tier takes {flag}: {tier_help}");
    }
    let bad = s.teff(&["eval-tier", "--tier", "zz"]);
    assert_eq!(bad.status.code(), Some(2), "an unknown tier is a usage error: {}", stderr(&bad));
}
