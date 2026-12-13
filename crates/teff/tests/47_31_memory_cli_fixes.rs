//! The confirmed 47-W6 review findings in `teff memory`: the T1 runner, the index catch-up and impossible dates (47-31).

use std::process::{Command, Output, Stdio};

use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
use teff_core::session;
use teff_store::{Db, TeffHome};

const QUESTION: &str = "why is the login lookup cached";
const ONE_QUESTION: &str = "[[question]]\nid = \"who-01\"\ncategory = \"who\"\n\
text = \"Who wrote the zzcode parser?\"\npinned_commit = \"c0ffee00\"\npinned_date = \"2026-11-07\"\n\
gold = [\"mem:zz\"]\nphrased_by = \"author\"\n";

struct Sandbox {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        Sandbox { home: tempfile::tempdir().expect("home"), project: tempfile::tempdir().expect("project") }
    }

    /// Runs `teff memory` with a cleared environment so no provider key reaches it.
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

    /// One memory written straight into the project's database, with its index row removed; returns its id.
    fn seed_unindexed(&self) -> String {
        let prepared = session::prepare_in(TeffHome::at(self.home.path()), self.project.path()).expect("prepare");
        let db = std::sync::Arc::new(Db::open(&prepared.folder.join("teff.db")).expect("db"));
        let store = MemoryStore::new(db.clone());
        let new = NewMemory::new("The login lookup is cached per session", MemoryType::Fact);
        let id = store.insert(&new).expect("insert").id;
        db.write(|tx| {
            tx.execute("DELETE FROM recall_rows", [])?;
            Ok(())
        })
        .expect("drop the index rows");
        db.flush().expect("flush");
        id
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn t1_runs_the_tier_runner() {
    let s = Sandbox::new();
    std::fs::write(s.project.path().join("one.toml"), ONE_QUESTION).expect("write set");
    // Only the new runner reads --stage and --size.
    let stage = s.teff(&["eval-tier", "--tier", "t1", "--stage", "zz", "--questions", "one.toml"]);
    assert_eq!(stage.status.code(), Some(2), "stdout: {} stderr: {}", stdout(&stage), stderr(&stage));
    assert!(stderr(&stage).contains("unknown stage zz"), "{}", stderr(&stage));
    let size = s.teff(&["eval-tier", "--tier", "t1", "--size", "7"]);
    assert_eq!(size.status.code(), Some(2), "stdout: {} stderr: {}", stdout(&size), stderr(&size));
    assert!(stderr(&size).contains("--size is 1000, 5000 or 20000"), "{}", stderr(&size));
    // A full run prints the new report, which counts under `score` where the earlier one had `overall`.
    let full = s.teff(&["eval-tier", "--tier", "t1", "--questions", "one.toml", "--json"]);
    assert_eq!(full.status.code(), Some(0), "stderr: {}", stderr(&full));
    let report: serde_json::Value = serde_json::from_str(stdout(&full).trim()).expect("one JSON object");
    assert_eq!((report["tier"].as_str(), report["score"]["n"].as_u64()), (Some("t1"), Some(1)), "{report}");
}

#[test]
fn ask_catches_the_index_up() {
    let s = Sandbox::new();
    let id = s.seed_unindexed();
    let out = s.teff(&["ask", QUESTION]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains(&format!("mem:{id}")), "{}", stdout(&out));
}

#[test]
fn february_31_is_refused() {
    let s = Sandbox::new();
    for bad in ["2024-02-31", "2023-02-29", "2024-04-31"] {
        let out = s.teff(&["ask", "--since", bad, QUESTION]);
        assert_eq!(out.status.code(), Some(2), "{bad}: {}", stdout(&out));
        assert!(stderr(&out).contains(&format!("invalid date `{bad}`; use YYYY-MM-DD or epoch milliseconds")), "{}", stderr(&out));
    }
    let leap = s.teff(&["ask", "--since", "2024-02-29", QUESTION]);
    assert_eq!(leap.status.code(), Some(0), "stderr: {}", stderr(&leap));
}
