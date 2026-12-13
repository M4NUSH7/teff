//! Review fix: `teff memory eval-tier --json --against` prints one JSON object.

use std::path::Path;
use std::process::{Command, Output, Stdio};

mod common;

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
    common::scrub_keys(&mut cmd);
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

fn json_of(out: &Output) -> serde_json::Value {
    let (text, errors) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "stderr: {errors}");
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("stdout is not one JSON object ({e}): {text}\nstderr: {errors}"))
}

#[test]
fn json_against_is_one_json_object() {
    let sandbox = Sandbox::new();
    let first = sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--json"]);
    let report = json_of(&first);
    std::fs::write(sandbox.project.path().join("first.json"), &first.stdout).expect("write report");
    let second = json_of(&sandbox.run(&["--tier", "t0", "--questions", "one.toml", "--json", "--against", "first.json"]));
    assert_eq!(second["before"]["hits"], report["overall"]["hits"]);
    assert_eq!(second["before"]["n"], report["overall"]["n"]);
    assert_eq!(second["before"]["n"], 1);
}
