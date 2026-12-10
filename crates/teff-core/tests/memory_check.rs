use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use teff_core::config::RecallWeights;
use teff_core::memory::check::{CheckLine, CheckReport, run_checks, run_checks_within, start_note};
use teff_core::memory::recall::RecallIndex;
use teff_core::protocol::Event;
use teff_store::Db;

fn setup() -> (tempfile::TempDir, Arc<Db>) {
    let root = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&root.path().join("teff.db")).unwrap());
    sql(
        &db,
        "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at)
              VALUES ('s', 'main', 'build', 'text', 1, 1)",
    );
    (root, db)
}

fn sql(db: &Db, sql: &str) {
    let sql = sql.to_string();
    db.write(move |tx| {
        tx.execute_batch(&sql)?;
        Ok(())
    })
    .unwrap();
}

fn check<'a>(report: &'a CheckReport, name: &str) -> &'a CheckLine {
    report.lines.iter().find(|line| line.name == name).unwrap()
}

fn decision(db: &Db) {
    sql(
        db,
        "INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at)
             VALUES ('d', 's', 1, 'request', 'understood', 1, 1)",
    );
}

fn mark(db: &Db) {
    sql(db, "INSERT INTO compile_runs (id, started_at, finished_at, through_decision, through_summary_at)
             VALUES ('r', 2, 3, 'd', 1)");
}

#[test]
fn clean_database_has_zero_counts_and_index_is_unavailable_before_merge() {
    let (root, db) = setup();
    let report = run_checks(&db, root.path()).unwrap();
    assert!(report.clean());
    assert_eq!(report.gaps(), 0);
    assert_eq!(report.lines.len(), 11);
    assert!(
        report
            .lines
            .iter()
            .all(|line| line.count.is_none_or(|count| count == 0))
    );
    sql(&db, "DROP TABLE IF EXISTS recall_rows");
    let report = run_checks(&db, root.path()).unwrap();
    for source in ["decisions", "turn_summaries", "memories", "commits"] {
        assert_eq!(check(&report, &format!("index_{source}")).count, None);
    }
    assert!(report.text().contains("index_decisions: n/a"));
}

#[test]
fn tool_turn_with_missing_or_mechanical_summary_is_one_gap() {
    let (root, db) = setup();
    sql(
        &db,
        "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, created_at)
             VALUES ('f1', 's', 1, 1, 'tool', 'read', 1), ('f2', 's', 1, 2, 'tool', 'read', 1),
                    ('f3', 's', 2, 1, 'model', NULL, 1)",
    );
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "turns_without_summary").count, Some(1));
    assert_eq!(check(&report, "turns_without_summary").ids, ["s:1"]);
    sql(
        &db,
        "INSERT INTO turn_summaries (session_id, turn, status, summary, created_at)
             VALUES ('s', 1, 'INFO', 'tools: read 2', 1)",
    );
    assert_eq!(
        check(
            &run_checks(&db, root.path()).unwrap(),
            "turns_without_summary"
        )
        .count,
        Some(1)
    );
    sql(
        &db,
        "UPDATE turn_summaries SET model = 'utility', summary = 'Read the requested files'",
    );
    assert_eq!(
        check(
            &run_checks(&db, root.path()).unwrap(),
            "turns_without_summary"
        )
        .count,
        Some(0)
    );
}

#[test]
fn decision_without_understanding_is_reported_by_id() {
    let (root, db) = setup();
    decision(&db);
    mark(&db);
    for value in ["NULL", "'   '"] {
        sql(
            &db,
            &format!("UPDATE decisions SET understanding = {value}"),
        );
        let report = run_checks(&db, root.path()).unwrap();
        assert_eq!(
            check(&report, "decisions_without_understanding").count,
            Some(1)
        );
        assert_eq!(check(&report, "decisions_without_understanding").ids, ["d"]);
    }
}

#[test]
fn compile_lag_has_decision_and_failure_turn_counts_ids_and_age() {
    let (root, db) = setup();
    decision(&db);
    sql(
        &db,
        "INSERT INTO turn_summaries (session_id, turn, status, summary, model, created_at)
             VALUES ('s', 1, 'FAILURE', 'Failed', 'utility', 1),
                    ('s', 2, 'PARTIAL', 'Incomplete', 'utility', 1),
                    ('s', 3, 'SUCCESS', 'Done', 'utility', 1)",
    );
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "compile_decisions").count, Some(1));
    assert_eq!(check(&report, "compile_decisions").ids, ["d"]);
    assert_eq!(check(&report, "compile_summaries").count, Some(2));
    assert_eq!(check(&report, "compile_summaries").ids, ["s:1", "s:2"]);
    assert!(check(&report, "compile_decisions").age_ms.unwrap() > 0);
    assert!(check(&report, "compile_summaries").age_ms.unwrap() > 0);
    mark(&db);
    sql(
        &db,
        "INSERT INTO compile_runs (id, started_at) VALUES ('unfinished', 100)",
    );
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "compile_decisions").count, Some(0));
    assert_eq!(check(&report, "compile_summaries").count, Some(0));
    sql(&db, "UPDATE compile_runs SET started_at = 1 WHERE id = 'r'");
    assert_eq!(
        check(&run_checks(&db, root.path()).unwrap(), "compile_summaries").count,
        Some(2)
    );
    sql(
        &db,
        "INSERT INTO memories (id, content, type, sources, created_at, updated_at)
             VALUES ('compiled', 'Failure lesson', 'fact', '[\"s:1\",\"s:2\"]', 1, 1)",
    );
    assert_eq!(
        check(&run_checks(&db, root.path()).unwrap(), "compile_summaries").count,
        Some(0)
    );
}

const SOURCES: [&str; 4] = ["decisions", "turn_summaries", "memories", "commits"];

fn seed_every_source(db: &Db) {
    decision(db);
    sql(
        db,
        "INSERT INTO turn_summaries (session_id, turn, status, summary, model, created_at)
             VALUES ('s', 1, 'INFO', 'Read files', 'utility', 1);
             INSERT INTO memories (id, content, type, sources, created_at, updated_at)
             VALUES ('m', 'A fact', 'fact', '[\"dec:d\"]', 1, 1);
             INSERT INTO commits (sha, subject, at) VALUES ('abc1234', 'fix: behavior', 1)",
    );
}

#[test]
fn index_lag_is_a_source_row_with_no_recall_row() {
    let (root, db) = setup();
    seed_every_source(&db);
    sql(&db, "DELETE FROM recall_rows");
    let report = run_checks(&db, root.path()).unwrap();
    for source in SOURCES {
        assert_eq!(check(&report, &format!("index_{source}")).count, Some(1), "{source}");
    }
    assert_eq!(check(&report, "index_memories").ids, ["m"]);
    RecallIndex::new(db.clone(), RecallWeights::default()).reindex(true).unwrap();
    let report = run_checks(&db, root.path()).unwrap();
    for source in SOURCES {
        assert_eq!(check(&report, &format!("index_{source}")).count, Some(0), "{source}");
    }
}

#[test]
fn rows_the_triggers_indexed_are_not_lag_whatever_the_watermark() {
    let (root, db) = setup();
    seed_every_source(&db);
    sql(&db, "DELETE FROM recall_meta");
    let report = run_checks(&db, root.path()).unwrap();
    for source in SOURCES {
        assert_eq!(check(&report, &format!("index_{source}")).count, Some(0), "{source}");
    }
    // a deleted memory is not indexed and is not lag
    sql(&db, "UPDATE memories SET deleted_at = 2; DELETE FROM recall_rows WHERE id = 'mem:m'");
    assert_eq!(check(&run_checks(&db, root.path()).unwrap(), "index_memories").count, Some(0));
}

#[test]
fn memories_need_at_least_one_resolvable_source() {
    let (root, db) = setup();
    decision(&db);
    std::fs::write(root.path().join("source.md"), "source").unwrap();
    sql(
        &db,
        "INSERT INTO turn_summaries (session_id, turn, status, summary, model, created_at)
             VALUES ('s', 1, 'INFO', 'Read files', 'utility', 1)",
    );
    for (id, sources) in [
        ("missing", "[]"),
        ("broken", "[\"dec:gone\",\"turn:gone:1\",\"missing.rs\"]"),
        ("decision", "[\"dec:d\"]"),
        ("legacy", "[\"d\"]"),
        ("turn", "[\"turn:s:1\"]"),
        ("old_turn", "[\"s:1\"]"),
        ("path", "[\"md:source.md:1\"]"),
        ("mixed", "[\"gone\",\"dec:d\"]"),
    ] {
        let id = id.to_string();
        let sources = sources.to_string();
        db.write(move |tx| {
            tx.execute(
                "INSERT INTO memories (id, content, type, sources, created_at, updated_at)
                        VALUES (?1, 'A fact', 'fact', ?2, 1, 1)",
                (id, sources),
            )?;
            Ok(())
        })
        .unwrap();
    }
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "memories_without_source").count, Some(2));
    assert_eq!(
        check(&report, "memories_without_source").ids,
        ["broken", "missing"]
    );
    sql(
        &db,
        "UPDATE memories SET deleted_at = 1 WHERE id IN ('broken', 'missing')",
    );
    assert_eq!(
        check(
            &run_checks(&db, root.path()).unwrap(),
            "memories_without_source"
        )
        .count,
        Some(0)
    );
}

#[test]
fn init_and_user_memories_need_no_resolvable_source() {
    let (root, db) = setup();
    sql(
        &db,
        "INSERT INTO memories (id, content, type, sources, trust, created_at, updated_at)
             VALUES ('init', 'A Rust workspace', 'fact', '[\"init\"]', 'model', 1, 1),
                    ('user', 'Use tabs', 'preference', '[]', 'user', 1, 1)",
    );
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "memories_without_source").count, Some(0));
    assert!(report.clean(), "{}", report.text());
    sql(
        &db,
        "INSERT INTO memories (id, content, type, sources, created_at, updated_at)
             VALUES ('model', 'A guess', 'fact', '[]', 1, 1)",
    );
    assert_eq!(check(&run_checks(&db, root.path()).unwrap(), "memories_without_source").ids, ["model"]);
}

async fn git(root: &Path, args: &[&str]) -> String {
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn commit_without_lineage_row_is_a_gap_and_commit_sources_resolve() {
    let (root, db) = setup();
    git(root.path(), &["init", "--quiet"]).await;
    assert_eq!(
        check(
            &run_checks(&db, root.path()).unwrap(),
            "commits_without_row"
        )
        .count,
        Some(0)
    );
    git(
        root.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "fix: behavior",
        ],
    )
    .await;
    let first = git(root.path(), &["rev-parse", "HEAD"]).await.trim().to_string();
    sql(
        &db,
        &format!("INSERT INTO commits (sha, subject, at) VALUES ('{first}', 'fix: behavior', {})", teff_store::now_ms()),
    );
    git(
        root.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "fix: second",
        ],
    )
    .await;
    let sha = git(root.path(), &["rev-parse", "HEAD"])
        .await
        .trim()
        .to_string();
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "commits_without_row").count, Some(1));
    assert_eq!(check(&report, "commits_without_row").ids, std::slice::from_ref(&sha));
    sql(
        &db,
        &format!(
            "INSERT INTO commits (sha, subject, at) VALUES ('{sha}', 'fix: behavior', 1);
        INSERT INTO memories (id, content, type, sources, created_at, updated_at)
        VALUES ('commit', 'A fact', 'fact', '[\"commit:{sha}\"]', 1, 1)"
        ),
    );
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "commits_without_row").count, Some(0));
    assert_eq!(check(&report, "memories_without_source").count, Some(0));
}

fn fixture_repo(root: &Path) {
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.test"],
        vec!["config", "commit.gpgsign", "false"],
        vec!["config", "core.autocrlf", "false"],
    ] {
        let status = std::process::Command::new("git").args(&args).current_dir(root).status().unwrap();
        assert!(status.success());
    }
}

fn commit_at(root: &Path, subject: &str, seconds: i64) -> String {
    let date = format!("{seconds} +0000");
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_COMMITTER_DATE", &date)
            .env("GIT_AUTHOR_DATE", &date)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    run(&["commit", "--allow-empty", "--quiet", "-m", subject]);
    run(&["rev-parse", "HEAD"])
}

#[test]
fn only_commits_from_the_first_commits_row_on_can_be_gaps() {
    let (root, db) = setup();
    fixture_repo(root.path());
    commit_at(root.path(), "a person's commit", 1_577_836_800);
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "commits_without_row").count, Some(0), "no commits row: nothing is teff's");
    let teff = commit_at(root.path(), "feat: teff made this", 1_609_459_200);
    sql(&db, &format!("INSERT INTO commits (sha, subject, at) VALUES ('{teff}', 'feat: teff made this', 1609459200000)"));
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "commits_without_row").count, Some(0), "history before the first row is not a gap");
    let lost = commit_at(root.path(), "fix: no row written", 1_640_995_200);
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "commits_without_row").ids, [lost]);
}

#[test]
fn a_git_timeout_is_a_warning_line_and_not_an_error() {
    let (root, db) = setup();
    fixture_repo(root.path());
    commit_at(root.path(), "a commit", 1_577_836_800);
    let report = run_checks_within(&db, root.path(), Duration::ZERO).unwrap();
    assert_eq!(check(&report, "commits_without_row").count, None);
    let warning = check(&report, "warning");
    assert_eq!(warning.count, None);
    assert_eq!(warning.ids, ["git history timed out"]);
    assert!(report.text().contains("git history timed out"));
    assert!(report.clean(), "a warning is not a gap");
    assert_eq!(check(&report, "markdown_summary_stale").count, None);
}

#[tokio::test]
async fn markdown_modified_stamps_report_only_later_git_changes() {
    let (root, db) = setup();
    git(root.path(), &["init", "--quiet"]).await;
    std::fs::create_dir(root.path().join("docs")).unwrap();
    for (path, text) in [
        (
            "old.md",
            "---\ndescription: Old summary\nmodified: 2000-01-01\n---\n# Body changed\n",
        ),
        (
            "current.md",
            "---\ndescription: Current summary\nmodified: 2999-01-01\n---\n# Current body\n",
        ),
        ("no-stamp.md", "# No modified stamp\n"),
    ] {
        std::fs::write(root.path().join("docs").join(path), text).unwrap();
    }
    git(root.path(), &["add", "--", "docs"]).await;
    git(
        root.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "docs: record bodies",
        ],
    )
    .await;
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(
        check(&report, "markdown_summary_stale").ids,
        ["md:docs/old.md"]
    );
    assert_eq!(check(&report, "markdown_summary_stale").count, Some(1));
    std::fs::write(
        root.path().join("docs/old.md"),
        "---\nmodified: 2999-01-01T00:00:00Z\n---\n# Updated summary\n",
    )
    .unwrap();
    assert_eq!(
        check(
            &run_checks(&db, root.path()).unwrap(),
            "markdown_summary_stale"
        )
        .count,
        Some(0)
    );
}

#[test]
fn json_is_one_object_with_counts_ids_age_and_null_for_unavailable() {
    let (root, db) = setup();
    decision(&db);
    sql(&db, "DROP TABLE IF EXISTS recall_rows");
    let report = run_checks(&db, root.path()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&report.json()).unwrap();
    assert!(json.is_object());
    let lines = json["lines"].as_array().unwrap();
    assert_eq!(lines.len(), report.lines.len());
    let lag = lines
        .iter()
        .find(|line| line["name"] == "compile_decisions")
        .unwrap();
    assert_eq!(lag["count"], 1);
    assert_eq!(lag["ids"], serde_json::json!(["d"]));
    assert!(lag["age_ms"].is_u64());
    assert!(
        lines
            .iter()
            .find(|line| line["name"] == "index_decisions")
            .unwrap()["count"]
            .is_null()
    );
    assert!(!report.clean());
    assert!(report.text().contains("compile_decisions: 1; oldest "));
}

#[tokio::test]
async fn start_note_emits_one_warning_and_stays_quiet_on_clean_or_error() {
    let (root, db) = setup();
    sql(
        &db,
        "INSERT INTO memories (id, content, type, created_at, updated_at) VALUES ('m', 'A fact', 'fact', 1, 1)",
    );
    let gaps = run_checks(&db, root.path()).unwrap().gaps();
    let (send, mut receive) = tokio::sync::mpsc::channel(4);
    start_note(db.clone(), root.path().into(), send.clone());
    let event = tokio::time::timeout(Duration::from_secs(10), receive.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event, Event::StatusNote { key, text } if key == "memory" && text == format!("memory: {gaps} gaps (teff memory check)"))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), receive.recv())
            .await
            .is_err()
    );
    let (full_send, mut full_receive) = tokio::sync::mpsc::channel(1);
    full_send
        .try_send(Event::StatusNote {
            key: "occupied".into(),
            text: String::new(),
        })
        .unwrap();
    start_note(db.clone(), root.path().into(), full_send);
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert!(full_receive.recv().await.is_some());
        assert!(full_receive.recv().await.is_none());
    })
    .await
    .unwrap();
    sql(&db, "DELETE FROM memories");
    start_note(db.clone(), root.path().into(), send.clone());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), receive.recv())
            .await
            .is_err()
    );
    sql(&db, "DROP TABLE decisions");
    assert!(run_checks(&db, root.path()).is_err());
    start_note(db, root.path().into(), send);
    assert!(
        tokio::time::timeout(Duration::from_secs(10), receive.recv())
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn sym_adr_and_stamped_path_sources_are_not_missing() {
    let (root, db) = setup();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::create_dir_all(root.path().join("docs/decisions")).unwrap();
    std::fs::write(root.path().join("src/a.rs"), "fn one() {}\nfn two() {}\n").unwrap();
    std::fs::write(root.path().join("docs/decisions/0033-memory.md"), "# 33\n").unwrap();
    let stamped = format!("src/a.rs:2#{}", teff_core::memory::verify::line_hash("fn two() {}"));
    sql(
        &db,
        &format!(
            "INSERT INTO index_files (path) VALUES ('src/a.rs');
             INSERT INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported)
               VALUES ('sym-two', 'src/a.rs', 'two', 'two', 'function', 'fn two()', 2, 2, 1);
             INSERT INTO memories (id, content, type, sources, created_at, updated_at) VALUES
               ('m-sym', 'a', 'fact', '[\"sym:two\"]', 1, 1),
               ('m-adr', 'b', 'fact', '[\"adr:0033\"]', 1, 1),
               ('m-path', 'c', 'fact', '[\"{stamped}\"]', 1, 1),
               ('m-gone', 'd', 'fact', '[\"sym:ghost\"]', 1, 1)"
        ),
    );
    let report = run_checks(&db, root.path()).unwrap();
    assert_eq!(check(&report, "memories_without_source").ids, ["m-gone"], "{}", report.text());
}

#[test]
fn a_git_read_that_gives_no_verdict_does_not_make_a_commit_source_missing() {
    let (root, db) = setup();
    fixture_repo(root.path());
    let sha = commit_at(root.path(), "a commit", 1_577_836_800);
    sql(
        &db,
        &format!("INSERT INTO memories (id, content, type, sources, created_at, updated_at) VALUES ('m', 'a', 'fact', '[\"commit:{sha}\"]', 1, 1)"),
    );
    let report = run_checks_within(&db, root.path(), Duration::ZERO).unwrap();
    assert_eq!(check(&report, "memories_without_source").count, Some(0), "{}", report.text());
}
