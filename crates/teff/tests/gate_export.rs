mod common;

use std::fs;
use std::path::Path;
use teff_core::config::TeffHome;
use teff_store::{Db, Library, ProjectRef};

const Q2: &str = "Does the plan cover the task?";
const Q3: &str = "Is the change inside the scope?";
const Q9: &str = "Is the requirement met?";
/// Commas, quotes and line breaks all need RFC 4180 quoting.
const NASTY: &str = "say \"hi\", then\r\nstop\nnow";

/// use, question, card, P(true) (None: abstain band), decision
type Row = (i64, &'static str, &'static str, Option<f64>, Option<&'static str>);

fn seed(db: &Db) {
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
            VALUES ('s','orchestrator','auto','efficient',0,0)",
            [],
        )?;
        for (id, outcome) in [("ok", Some("success")), ("bad", Some("failure")), ("part", Some("partial")), ("open", None)] {
            tx.execute(
                "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,
                behaviour,hard,soft,missing,conflicts,evidence_refs,outcome,created_at)
                VALUES (?1,'s',1,'T','plan',1,'yes',0.9,'proceed','[]','[]','[]','[]','[]',?2,1)",
                rusqlite::params![id, outcome],
            )?;
        }
        let rows: [Row; 12] = [
            (2, Q2, "plan one", Some(0.9), Some("ok")),
            (2, Q2, NASTY, Some(0.2), Some("bad")),
            (2, Q2, "plan three", Some(0.7), Some("bad")),
            (2, Q2, "plan abstained", None, Some("ok")),
            (2, Q2, "plan partial", Some(0.9), Some("part")),
            (2, Q2, "plan open", Some(0.9), Some("open")),
            (2, Q2, "plan unlinked", Some(0.9), None),
            (3, Q3, "scope one", Some(0.9), Some("ok")),
            (3, Q3, "scope two", Some(0.8), Some("ok")),
            (9, Q9, "req one", Some(0.4), Some("ok")),
            (9, Q9, "req two", Some(0.4), Some("bad")),
            (4, "Do the plans conflict?", "other use", Some(0.9), Some("ok")),
        ];
        for (n, (use_no, question, card, p, decision)) in rows.into_iter().enumerate() {
            let (probabilities, decoded) = match p {
                Some(p) => (format!("[{p}]"), format!("{{\"noul\":{}}}", p >= 0.5)),
                None => ("[0.5]".into(), "\"unknown\"".into()),
            };
            tx.execute(
                "INSERT INTO judge_answers(id,session_id,use_no,card_sha,card,question,kind,options,
                probabilities,decoded,checkpoint,cached,gate_decision_id,created_at)
                VALUES (?1,'s',?2,'sha',?3,?4,'noul','[]',?5,?6,'ck',0,?7,?8)",
                rusqlite::params![format!("a{n}"), use_no, card, question, probabilities, decoded, decision, n as i64],
            )?;
        }
        Ok(())
    })
    .expect("seed");
}

/// A registered project named `proj` with the seeded database.
fn project(home: &Path) -> TeffHome {
    let home = TeffHome::at(home);
    home.ensure().expect("ensure home");
    let repo = home.root().join("user").join("repo");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    let library = Library::open(&home).expect("library");
    library
        .touch(&ProjectRef { id: "abcdef12".into(), name: "proj".into(), root: repo.clone(), is_git: true })
        .expect("touch");
    seed(&Db::open(&teff_store::StorePaths::at(repo.join(".teff").join("state")).memory_db()).expect("db"));
    home
}

/// Reads RFC 4180 records: quoted fields keep commas and line breaks, `""` is a quote.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field) = (vec![], vec![], String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (_, c) => field.push(c),
        }
    }
    rows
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
fn csv_export_writes_text_label_files_a_readme_and_counts() {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = project(tmp.path());
    let out = tmp.path().join("ge");
    let (ok, stdout, stderr) = run(&home, &["gate", "export", "--project", "proj", "--out", &out.to_string_lossy()]);
    assert!(ok, "{stderr}");

    let mut files: Vec<_> = fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    files.sort();
    assert_eq!(
        files,
        ["README.txt", "gate-u2-does-the-plan-cover-the-task.csv", "gate-u9-is-the-requirement-met.csv"]
            .map(String::from),
        "use 3 has one label: {stdout}"
    );

    let csv = fs::read_to_string(out.join("gate-u2-does-the-plan-cover-the-task.csv")).unwrap();
    assert!(csv.starts_with("text,label\r\n"), "{csv:?}");
    assert!(csv.contains("\"say \"\"hi\"\", then\r\nstop\nnow\",false\r\n"), "{csv:?}");
    // Truth from the outcome: success -> true, failure -> false; abstain, partial, open, unlinked skipped.
    assert_eq!(
        parse_csv(&csv),
        vec![
            vec!["text".to_string(), "label".to_string()],
            vec!["plan one".into(), "true".into()],
            vec![NASTY.into(), "false".into()],
            vec!["plan three".into(), "false".into()],
        ]
    );

    let readme = fs::read_to_string(out.join("README.txt")).unwrap();
    assert!(
        readme.contains(&format!(
            "data: gate-u2-does-the-plan-cover-the-task.csv  text column: text  label column: label  instructions: \"{Q2}\""
        )),
        "{readme}"
    );
    assert!(readme.contains(&format!("question: {Q9}")), "{readme}");
    assert!(!readme.contains(Q3), "{readme}");

    assert!(stdout.contains("gate-u2-does-the-plan-cover-the-task.csv  3 rows"), "{stdout}");
    assert!(stdout.contains("gate-u9-is-the-requirement-met.csv  2 rows"), "{stdout}");
    assert!(stdout.contains("skipped  3 no outcome, 1 abstain band, 2 single label"), "{stdout}");
}

#[test]
fn jsonl_export_writes_one_file_of_state_questions_expected_rows() {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = project(tmp.path());
    let out = tmp.path().join("ge");
    let (ok, stdout, stderr) = run(&home, &["gate", "export", "--project", "proj", "--jsonl", "--out", &out.to_string_lossy()]);
    assert!(ok, "{stderr}");
    assert!(!out.join("README.txt").exists());
    let rows: Vec<serde_json::Value> = fs::read_to_string(out.join("gate.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 5, "{stdout}");
    assert_eq!(
        rows[0],
        serde_json::json!({"state": "plan one",
            "questions": {"q": {"type": "noul", "instructions": Q2}},
            "expected": {"q": "true"}})
    );
    assert_eq!(rows[1]["state"], NASTY);
    assert_eq!(rows[1]["expected"]["q"], "false");
    assert!(stdout.contains("gate.jsonl  5 rows"), "{stdout}");
    assert!(stdout.contains("skipped  3 no outcome, 1 abstain band, 2 single label"), "{stdout}");
}

#[test]
fn default_folder_and_errors() {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = project(tmp.path());
    let (ok, stdout, stderr) = run(&home, &["gate", "export", "--project", "proj"]);
    assert!(ok, "{stderr}");
    let folder = home.root().join("library").join("proj-abcdef12").join("gate-export");
    assert!(folder.join("README.txt").is_file(), "{stdout}");

    let (ok, _, stderr) = run(&home, &["gate", "export", "--project", "nope"]);
    assert!(!ok);
    assert!(stderr.contains("no project named nope"), "{stderr}");
}

#[test]
fn nothing_to_export_writes_no_files() {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = TeffHome::at(tmp.path());
    home.ensure().expect("ensure home");
    let library = Library::open(&home).expect("library");
    let repo = tempfile::tempdir().expect("repo");
    library
        .touch(&ProjectRef { id: "11111111".into(), name: "empty".into(), root: repo.path().to_path_buf(), is_git: false })
        .expect("touch");
    drop(Db::open(&teff_store::StorePaths::at(repo.path().join(".teff").join("state")).memory_db()).expect("db"));
    let out = tmp.path().join("ge");
    let (ok, stdout, stderr) = run(&home, &["gate", "export", "--project", "empty", "--out", &out.to_string_lossy()]);
    assert!(ok, "{stderr}");
    assert!(!out.exists(), "{stdout}");
    assert!(stdout.contains("nothing to export"), "{stdout}");
    assert!(stdout.contains("skipped  0 no outcome, 0 abstain band, 0 single label"), "{stdout}");
}
