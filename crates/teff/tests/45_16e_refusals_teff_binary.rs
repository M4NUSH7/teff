//! The provider and gate calibrate refusals end with `; next: <step>`; the reason, exit code and files stay.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{run_teff, stderr};
use teff_core::config::TeffHome;
use teff_store::{Db, Library, ProjectRef};

/// P(true) of the judge and what the task outcome said, as (p, count, successes).
const GROUPS: [(f64, usize, usize); 5] = [(0.95, 20, 20), (0.85, 15, 15), (0.6, 10, 5), (0.4, 10, 5), (0.05, 20, 0)];

/// One refusal as the command prints it: the old reason first, then the step.
struct Case {
    out: Output,
    reason: &'static str,
    step: &'static str,
}

fn seed(db: &Db) {
    db.write(move |tx| {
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
        for &(p, count, successes) in &GROUPS {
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
}

/// A home with a registered project named `proj` and the seeded database.
fn home_with_project(root: &Path) -> TeffHome {
    let home = TeffHome::at(root);
    home.ensure().expect("ensure home");
    let repo: PathBuf = home.root().join("user").join("repo");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    let library = Library::open(&home).expect("library");
    library
        .touch(&ProjectRef { id: "abcdef12".into(), name: "proj".into(), root: repo.clone(), is_git: true })
        .expect("touch");
    seed(&Db::open(&teff_store::StorePaths::at(repo.join(".teff").join("state")).memory_db()).expect("db"));
    home
}

fn empty_home(root: &Path) -> TeffHome {
    let home = TeffHome::at(root);
    home.ensure().expect("ensure home");
    home
}

fn default_address() -> Case {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = empty_home(tmp.path());
    Case {
        out: run_teff(&["provider", "add", "openrouter", "--base-url", "http://x"], home.root(), &[]),
        reason: "openrouter is a default provider; its address cannot be changed",
        step: "add your own endpoint under another id with teff provider add <id> --base-url <url> --format <format>",
    }
}

fn unusable_id() -> Case {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = empty_home(tmp.path());
    Case {
        out: run_teff(&["provider", "add", "bad id"], home.root(), &[]),
        reason: "`bad id` is not a usable provider id (letters, digits, `-` and `_`)",
        step: "choose an id of letters, digits, - and _",
    }
}

fn bad_base_url() -> Case {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = empty_home(tmp.path());
    Case {
        out: run_teff(&["provider", "add", "mine", "--base-url", "ftp://x", "--format", "chat_completions"], home.root(), &[]),
        reason: "base URL `ftp://x` must start with http:// or https://",
        step: "give a full address such as https://host/v1",
    }
}

fn reversed_band() -> Case {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = home_with_project(tmp.path());
    Case {
        out: run_teff(&["gate", "calibrate", "--project", "proj", "--target", "0.8", "--apply", "user"], home.root(), &[]),
        reason: "not applied: the band 0.50-0.50 has low at or above high; nothing was written",
        step: "run teff gate calibrate without --apply to see a usable band",
    }
}

fn all_cases() -> Vec<Case> {
    vec![default_address(), unusable_id(), bad_base_url(), reversed_band()]
}

/// The one stderr line that carries the refusal.
fn refusal(case: &Case) -> String {
    let text = stderr(&case.out);
    text.lines().find(|l| l.contains(case.reason)).unwrap_or_else(|| panic!("no refusal in:\n{text}")).to_string()
}

#[test]
fn a_default_provider_address_refusal_names_a_next_step() {
    let case = default_address();
    assert!(!case.out.status.success());
    let text = stderr(&case.out);
    assert!(text.contains("; next: add your own endpoint under another id with teff provider add"), "{text}");
}

#[test]
fn an_unusable_id_names_a_next_step() {
    let case = unusable_id();
    assert!(!case.out.status.success());
    let text = stderr(&case.out);
    assert!(text.contains("; next: choose an id of letters, digits, - and _"), "{text}");
}

#[test]
fn a_bad_base_url_names_a_next_step() {
    let case = bad_base_url();
    assert!(!case.out.status.success());
    let text = stderr(&case.out);
    assert!(text.contains("; next: give a full address such as https://host/v1"), "{text}");
}

#[test]
fn the_calibrate_band_refusal_names_a_next_step() {
    let case = reversed_band();
    assert!(!case.out.status.success());
    let text = stderr(&case.out);
    assert!(text.contains("; next: run teff gate calibrate without --apply to see a usable band"), "{text}");
}

#[test]
fn the_reason_before_next_is_unchanged() {
    for case in all_cases() {
        let line = refusal(&case);
        let (before, after) = line.split_once(&format!("{}; next: ", case.reason)).unwrap_or_else(|| panic!("no next step in `{line}`"));
        assert!(!before.contains("; next: "), "{line}");
        assert_eq!(after.trim_end(), case.step);
        assert!(after.chars().count() <= 200, "{line}");
    }
}

#[test]
fn exit_codes_are_unchanged() {
    for case in all_cases() {
        assert_eq!(case.out.status.code(), Some(1), "{}", stderr(&case.out));
    }
}
