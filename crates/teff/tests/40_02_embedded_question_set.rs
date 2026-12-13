//! `teff memory eval` scores the question set built into the binary, in any folder.

use std::path::Path;
use std::process::{Command, Output, Stdio};

const EMBEDDED: &str = include_str!("../../../benchmarks/memory/questions.toml");
const MEMORY: &str = include_str!("../src/cmd/memory.rs");
const MEMORY_FIND: &str = include_str!("../src/cmd/memory_find.rs");
const MEMORY_TUNE: &str = include_str!("../src/cmd/memory_tune.rs");

const ONE_QUESTION: &str = "[[question]]\nid = \"abstention-01\"\ncategory = \"abstention\"\n\
text = \"Why did teff switch its database from SQLite to a server database?\"\n\
pinned_commit = \"107fee6f\"\npinned_date = \"2026-11-07\"\ngold = []\nphrased_by = \"author\"\n";

// Spawns teff with a cleared environment so no provider key reaches it (eval reads none).
fn eval(args: &[&str], home: &Path, project: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    cmd.env_clear();
    for keep in ["PATH", "SystemRoot", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    cmd.args(["memory", "eval"])
        .args(args)
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .expect("run teff")
}

fn overall_n(out: &Output) -> u64 {
    let text = String::from_utf8_lossy(&out.stdout);
    let json: serde_json::Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {text}\nstderr: {}", String::from_utf8_lossy(&out.stderr)));
    json["overall"]["n"].as_u64().expect("overall.n")
}

#[test]
fn eval_in_an_empty_folder_scores_the_embedded_set() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let out = eval(&["--json"], home.path(), project.path());
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(overall_n(&out), 199);
}

#[test]
fn a_project_copy_of_the_set_is_not_read() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let dir = project.path().join("benchmarks").join("memory");
    std::fs::create_dir_all(&dir).expect("create dir");
    std::fs::write(dir.join("questions.toml"), ONE_QUESTION).expect("write copy");
    let out = eval(&["--json"], home.path(), project.path());
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(overall_n(&out), 199);
}

#[test]
fn questions_flag_reads_the_named_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    std::fs::write(project.path().join("one.toml"), ONE_QUESTION).expect("write set");
    let out = eval(&["--json", "--questions", "one.toml"], home.path(), project.path());
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(overall_n(&out), 1);
}

#[test]
fn unreadable_questions_file_is_exit_2() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let out = eval(&["--json", "--questions", "nope.toml"], home.path(), project.path());
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope.toml"));
}

#[test]
fn embedded_file_has_no_private_gold_and_199_questions() {
    assert!(!EMBEDDED.contains("research-0"), "a gold id names a private research file");
    assert!(!EMBEDDED.contains("id = \"multi-hop-08\""), "multi-hop-08 must be removed");
    let count = EMBEDDED.lines().filter(|l| l.trim_end() == "[[question]]").count();
    assert_eq!(count, 199);
}

#[test]
fn no_eval_path_joins_the_source_tree_name() {
    let name = ["join(\"benchmarks/memory/", "questions.toml\")"].concat();
    for (file, text) in [("memory.rs", MEMORY), ("memory_find.rs", MEMORY_FIND), ("memory_tune.rs", MEMORY_TUNE)] {
        assert!(!text.contains(&name), "{file} still joins the source tree name");
    }
}
