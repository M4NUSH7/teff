mod common;

use std::fs;
use std::path::{Path, PathBuf};
use teff_core::config::TeffHome;
use teff_store::{Db, Library, ProjectRef};

/// P(true) of the judge and what the task outcome said, as (p, count, successes).
/// 20 sure yeses, 15 at 0.85 (all true), 10 mixed at 0.6, 10 mixed at 0.4, 20 sure noes.
const GROUPS: [(f64, usize, usize); 5] = [(0.95, 20, 20), (0.85, 15, 15), (0.6, 10, 5), (0.4, 10, 5), (0.05, 20, 0)];

fn seed(db: &Db, groups: &[(f64, usize, usize)]) {
    let groups = groups.to_vec();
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
        for &(p, count, successes) in &groups {
            for i in 0..count {
                let decision = if i < successes { "ok" } else { "bad" };
                // An answer inside the default band is unsure: its row says unknown and the judge's own p sits in first_probabilities.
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

/// A registered project named `proj` with the seeded database; returns the home and the repo.
fn project(home: &Path, groups: &[(f64, usize, usize)]) -> (TeffHome, PathBuf) {
    let home = TeffHome::at(home);
    home.ensure().expect("ensure home");
    let repo = home.root().join("user").join("repo");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    let library = Library::open(&home).expect("library");
    library
        .touch(&ProjectRef { id: "abcdef12".into(), name: "proj".into(), root: repo.clone(), is_git: true })
        .expect("touch");
    seed(&Db::open(&teff_store::StorePaths::at(repo.join(".teff").join("state")).memory_db()).expect("db"), groups);
    (home, repo)
}

fn run(home: &TeffHome, args: &[&str]) -> (bool, String, String) {
    let out = common::run_teff(args, home.root(), &[]);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn calibrate_prints_the_current_and_suggested_band_the_counts_and_how_to_change_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, _) = project(tmp.path(), &GROUPS);
    let (ok, stdout, stderr) = run(&home, &["gate", "calibrate", "--project", "proj"]);
    assert!(ok, "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        [
            "current band    0.30-0.90",
            "suggested band  0.39-0.61   (target 0.95)",
            "settled answers use 2: 75",
            "sent to the reviewer  now 47%, suggested 27%",
            "change with: teff gate calibrate --apply user  (or project)",
        ],
        "{stdout}"
    );
    // Nothing was written.
    assert!(!home.root().join("config.toml").exists() || !fs::read_to_string(home.root().join("config.toml")).unwrap().contains("unsure_"));
}

#[test]
fn target_changes_the_suggested_band() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, _) = project(tmp.path(), &GROUPS);
    let (ok, stdout, stderr) = run(&home, &["gate", "calibrate", "--project", "proj", "--target", "0.8"]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("suggested band  0.50-0.50   (target 0.80)"), "{stdout}");
}

#[test]
fn apply_user_writes_both_keys_to_the_user_file() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, repo) = project(tmp.path(), &GROUPS);
    let (ok, stdout, stderr) = run(&home, &["gate", "calibrate", "--project", "proj", "--apply", "user"]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("Set the unsure band to 0.39-0.61 (saved to user)"), "{stdout}");
    assert!(!stdout.contains("change with:"), "{stdout}");
    let text = fs::read_to_string(home.root().join("config.toml")).expect("user config");
    assert!(text.contains("unsure_low = 0.39") && text.contains("unsure_high = 0.61"), "{text}");
    assert!(!repo.join(".teff").join("config.toml").exists());
}

#[test]
fn apply_project_writes_the_project_file_too() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, repo) = project(tmp.path(), &GROUPS);
    let (ok, stdout, stderr) = run(&home, &["gate", "calibrate", "--project", "proj", "--apply", "project"]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("Set the unsure band to 0.39-0.61 (saved to project)"), "{stdout}");
    let text = fs::read_to_string(repo.join(".teff").join("config.toml")).expect("project config");
    assert!(text.contains("unsure_low = 0.39") && text.contains("unsure_high = 0.61"), "{text}");
    assert!(!home.root().join("config.toml").exists() || !fs::read_to_string(home.root().join("config.toml")).unwrap().contains("unsure_"));
}

#[test]
fn too_few_settled_answers_exit_zero_with_the_message_and_write_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, repo) = project(tmp.path(), &[(0.95, 10, 10)]);
    let (ok, stdout, stderr) = run(&home, &["gate", "calibrate", "--project", "proj", "--apply", "user"]);
    assert!(ok, "{stderr}");
    assert_eq!(stdout.trim(), "not enough settled answers (10 of 30 needed)");
    assert!(!home.root().join("config.toml").exists());
    assert!(!repo.join(".teff").join("config.toml").exists());
}

#[test]
fn an_unknown_apply_place_or_a_bad_target_is_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (home, _) = project(tmp.path(), &GROUPS);
    let (ok, _, _) = run(&home, &["gate", "calibrate", "--project", "proj", "--apply", "everywhere"]);
    assert!(!ok);
    let (ok, _, stderr) = run(&home, &["gate", "calibrate", "--project", "proj", "--target", "1.5"]);
    assert!(!ok);
    assert!(stderr.contains("--target must be between 0 and 1"), "{stderr}");
}
