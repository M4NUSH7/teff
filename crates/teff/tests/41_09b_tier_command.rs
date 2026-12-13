//! `teff memory eval-tier`: tiers T0 and T1 on the project's own store, and the same-store check.

use std::path::Path;
use std::process::{Command, Output, Stdio};

const ONE_QUESTION: &str = "[[question]]\nid = \"who-01\"\ncategory = \"who\"\n\
text = \"Who wrote the zzcode parser?\"\npinned_commit = \"c0ffee00\"\npinned_date = \"2026-11-07\"\n\
gold = [\"mem:zz\"]\nphrased_by = \"author\"\n";

// Spawns teff with a cleared environment so no provider key reaches it (the tiers read none).
fn teff(args: &[&str], home: &Path, project: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    cmd.env_clear();
    for keep in ["PATH", "SystemRoot", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    cmd.args(["memory", "eval-tier"])
        .args(args)
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .expect("run teff")
}

struct Sandbox {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let sandbox = Sandbox { home: tempfile::tempdir().expect("home"), project: tempfile::tempdir().expect("project") };
        std::fs::write(sandbox.project.path().join("one.toml"), ONE_QUESTION).expect("write set");
        sandbox
    }

    fn run(&self, args: &[&str]) -> Output {
        teff(args, self.home.path(), self.project.path())
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json_of(out: &Output) -> serde_json::Value {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    let text = stdout(out);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("stdout is not one JSON object ({e}): {text}\nstderr: {}", stderr(out)))
}

#[test]
fn t0_on_an_empty_store_reports_not_written() {
    let sandbox = Sandbox::new();
    let report = json_of(&sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--json"]));
    assert_eq!(report["lost"][0]["lost_at"], "not written");
    assert_eq!(report["overall"]["n"], 1);
    assert_eq!(report["overall"]["hits"], 0);
    assert_eq!(report["store_id"].as_str().map(str::len), Some(16));
}

#[test]
fn t1_runs_and_reports_the_store_id() {
    let sandbox = Sandbox::new();
    let t0 = json_of(&sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--json"]));
    let t1 = json_of(&sandbox.run(&["--tier", "t1", "--questions", "one.toml", "--json"]));
    assert_eq!(t1["tier"], "t1");
    assert_eq!(t1["store_id"], t0["store_id"]);
}

#[test]
fn an_unknown_tier_is_exit_2() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["--tier", "zz", "--questions", "one.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("unknown tier zz"), "stderr: {}", stderr(&out));
}

#[test]
fn an_invalid_set_is_exit_2() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["--tier", "t0", "--questions", "nope.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("nope.toml"), "stderr: {}", stderr(&out));
}

#[test]
fn against_a_report_of_another_store_is_refused() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.project.path().join("old.json"), "{\"store_id\":\"0000000000000000\"}").expect("write report");
    let out = sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--against", "old.json"]);
    assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("store mismatch"), "stderr: {}", stderr(&out));
}

#[test]
fn against_a_report_of_the_same_store_prints_before() {
    let sandbox = Sandbox::new();
    let first = sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--json"]);
    json_of(&first);
    std::fs::write(sandbox.project.path().join("first.json"), stdout(&first)).expect("write report");
    let out = sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--against", "first.json"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("before: 0/1"), "stdout: {}", stdout(&out));
}
