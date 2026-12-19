//! The binary reads and writes the `judge.*` settings only.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use teff_core::config::TeffHome;
use teff_store::{Db, Library, ProjectRef};

const OLD_SPELLINGS: [&str; 4] = ["config.local", ".local.judge", "[local]", "local.judge"];

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "fixtures") {
                rust_files(&path, found);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn no_local_section_left_in_the_crate() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);
    assert!(files.len() > 20, "the scan found only {} files", files.len());
    let mut hits = Vec::new();
    for file in files {
        if file
            .file_name()
            .is_some_and(|n| n == "44_12c_judge_section_cli.rs" || n == "44_13c_no_laya.rs" || n == "49_01h_cli_renames_and_upgrade.rs")
        {
            continue;
        }
        let text = fs::read_to_string(&file).expect("read source");
        for (n, line) in text.lines().enumerate() {
            if OLD_SPELLINGS.iter().any(|s| line.contains(s)) {
                hits.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(hits.is_empty(), "old settings spellings left:\n{}", hits.join("\n"));
}

/// A registered project `proj` with 75 settled answers: the suggested band is 0.39-0.61.
fn project(home: &Path) -> (TeffHome, PathBuf) {
    let home = TeffHome::at(home);
    home.ensure().expect("ensure home");
    let repo = home.root().join("user").join("repo");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    let library = Library::open(&home).expect("library");
    library
        .touch(&ProjectRef { id: "abcdef12".into(), name: "proj".into(), root: repo.clone(), is_git: true })
        .expect("touch");
    let db = Db::open(&teff_store::StorePaths::at(repo.join(".teff").join("state")).memory_db()).expect("db");
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
            VALUES ('s','orchestrator','auto','efficient',0,0)",
            [],
        )?;
        for (id, outcome) in [("ok", "success"), ("bad", "failure")] {
            tx.execute(
                "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,
                behaviour,hard,soft,missing,conflicts,evidence_refs,outcome,created_at)
                VALUES (?1,'s',1,'T','plan',1,'yes',0.9,'proceed','[]','[]','[]','[]','[]',?2,1)",
                rusqlite::params![id, outcome],
            )?;
        }
        let mut n = 0;
        for (p, count, successes) in [(0.95, 20, 20), (0.85, 15, 15), (0.6, 10, 5), (0.4, 10, 5), (0.05, 20, 0)] {
            for i in 0..count {
                let decision = if i < successes { "ok" } else { "bad" };
                let (probabilities, decoded) = if (0.30..=0.90).contains(&p) {
                    ("[0.5]".to_string(), "\"unknown\"".to_string())
                } else {
                    (format!("[{p}]"), format!("{{\"noul\":{}}}", p >= 0.5))
                };
                tx.execute(
                    "INSERT INTO judge_answers(id,session_id,use_no,card_sha,card,question,kind,options,
                    probabilities,decoded,checkpoint,cached,gate_decision_id,created_at,judge,first_probabilities)
                    VALUES (?1,'s',2,'sha','card','Does the plan cover the task?','noul','[]',?2,?3,'ck',0,?4,?5,'remote',?6)",
                    rusqlite::params![format!("a{n}"), probabilities, decoded, decision, n as i64, format!("[{p}]")],
                )?;
                n += 1;
            }
        }
        Ok(())
    })
    .expect("seed");
    (home, repo)
}

#[test]
fn gate_calibrate_writes_the_judge_keys() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, repo) = project(tmp.path());
    let out = common::run_teff(&["gate", "calibrate", "--project", "proj", "--apply", "project"], home.root(), &[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = fs::read_to_string(repo.join(".teff").join("config.toml")).expect("project config");
    let written: toml::Table = toml::from_str(&text).expect("toml");
    let judge = written.get("judge").unwrap_or_else(|| panic!("no judge table:\n{text}"));
    assert_eq!(judge.get("unsure_low").and_then(toml::Value::as_float), Some(0.39), "{text}");
    assert_eq!(judge.get("unsure_high").and_then(toml::Value::as_float), Some(0.61), "{text}");
    assert!(!written.contains_key("local"), "{text}");
}

#[test]
fn doctor_redact_error_names_judge_redact() {
    let tmp = tempfile::tempdir().expect("tmp");
    fs::write(tmp.path().join("config.toml"), "[judge]\nredact = ['(']\n").expect("config");
    let out = common::run_teff(&["doctor"], tmp.path(), &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("invalid judge.redact pattern 1"), "{text}");
}

#[test]
fn teff_config_refuses_local_judge() {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = common::run_teff(&["config", "local.judge", "auto"], tmp.path(), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the old key was accepted: {}", String::from_utf8_lossy(&out.stdout));
    assert!(stderr.contains("use judge.mode"), "{stderr}");
    assert!(stderr.contains("run teff config upgrade"), "{stderr}");
}
