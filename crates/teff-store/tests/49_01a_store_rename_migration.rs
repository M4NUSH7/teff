//! Migration 0030: `laya_answers` becomes `judge_answers`, `laya_difficulty` becomes `judge_difficulty`, `decisions` becomes `prompts`, `usage_log.agent_type` becomes `role`; and `Db::open` keeps a `.bak` copy of a database it upgrades.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use teff_store::rows::{self, Decision, Session, Usage};
use teff_store::{Db, now_ms};

const NEW_MIGRATION: &str = "0030_rename_batch.sql";
const OLD_NAMES: [&str; 4] = ["laya", "decisions_fts", "recall_decisions", "agent_type"];

/// The answer columns, in the order `answer_sql` fills them: every column of the table, with those added by later migrations.
const ANSWER_COLUMNS: &str = "id, session_id, use_no, card_sha, card, question, kind, options, probabilities, decoded, checkpoint, cached, gate_decision_id, created_at, judge, judge_model, context_sha, latency_ms, first_probabilities, \"cascade\", reviewer_model, source, question_sha";

/// One answer row with every column set.
fn answer_sql(table: &str, id: &str, judge: &str) -> String {
    format!(
        "INSERT INTO {table} ({ANSWER_COLUMNS}) VALUES ('{id}', 's1', 7, 'card-sha', 'the card', 'which?', 'choice', '[\"a\",\"b\"]', '[0.9,0.1]', 'a', 'full', 1, NULL, 11, '{judge}', 'model-x', 'ctx-sha', 42, '[0.8,0.2]', '[\"first\"]', 'model-y', 'google', 'q-sha')"
    )
}

/// What `answer_sql` stored, joined: every column except the id and the judge.
const ANSWER_JOINED: &str = "session_id||'|'||use_no||'|'||card_sha||'|'||card||'|'||question||'|'||kind||'|'||options||'|'||probabilities||'|'||decoded||'|'||checkpoint||'|'||cached||'|'||created_at||'|'||judge_model||'|'||context_sha||'|'||latency_ms||'|'||first_probabilities||'|'||\"cascade\"||'|'||reviewer_model||'|'||source||'|'||question_sha";
const ANSWER_EXPECTED: &str = "s1|7|card-sha|the card|which?|choice|[\"a\",\"b\"]|[0.9,0.1]|a|full|1|11|model-x|ctx-sha|42|[0.8,0.2]|[\"first\"]|model-y|google|q-sha";

/// One row for each renamed table, written with the old names.
const OLD_ROWS: &str = "
INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, created_at, agent_type) VALUES ('u1', 's1', 1, 'p', 'm', 10, 5, 1, 'worker');
INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, created_at, agent_type) VALUES ('u2', 's1', 2, 'p', 'm', 20, 6, 2, 'reviewer');
INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, created_at) VALUES ('u3', 's1', 3, 'p', 'm', 30, 7, 3);
INSERT INTO routing_outcomes (id, session_id, turn, task_id, role, attempt, difficulty, static_difficulty, laya_difficulty, confidence, outcome, created_at) VALUES ('r1', 's1', 1, 't1', 'worker', 1, 0.5, 0.4, 0.75, 0.9, 'success', 1);
INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d-old', 's1', 1, 'the wombat prompt from before', 'about wombats', 1, 1);
";

fn session() -> Session {
    Session {
        id: "s1".into(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: 1,
        updated_at: 1,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    }
}

/// The SQL file names of the `PROJECT` list, in order.
fn project_files() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations/mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_string()).collect()
}

/// A database as the release before this one left it: every earlier migration applied and one row per renamed table. Returns the migration count.
fn build_old(path: &Path) -> usize {
    let files = project_files();
    let at = files.iter().position(|f| f == NEW_MIGRATION).expect("the rename migration is registered");
    let before = &files[..at];
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    for file in before {
        let sql = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations").join(file)).unwrap();
        conn.execute_batch(&sql).unwrap();
    }
    conn.pragma_update(None, "user_version", before.len() as i64).unwrap();
    rows::insert_session(&conn, &session()).unwrap();
    conn.execute_batch(OLD_ROWS).unwrap();
    for (id, judge) in [("a-laya", "laya"), ("a-remote", "remote"), ("a-fallback", "fallback")] {
        conn.execute_batch(&answer_sql("laya_answers", id, judge)).unwrap();
    }
    before.len()
}

fn bak(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// An old database opened once, so it is upgraded.
fn upgraded() -> (tempfile::TempDir, PathBuf, Db) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    build_old(&path);
    let db = Db::open(&path).unwrap();
    (dir, path, db)
}

fn strings(db: &Db, sql: &str) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare(sql)?;
        let out = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(out)
    })
    .unwrap()
}

fn columns(db: &Db, table: &str) -> Vec<String> {
    let sql = format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid");
    db.read(move |c| {
        let mut stmt = c.prepare(&sql)?;
        let out = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(out)
    })
    .unwrap()
}

fn count(db: &Db, sql: String) -> i64 {
    db.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
}

/// The schema, the version and the row counts of a database file, as text.
fn snapshot(path: &Path) -> String {
    let c = Connection::open(path).unwrap();
    let mut stmt = c.prepare("SELECT type || ' ' || name || ' ' || coalesce(sql, '') FROM sqlite_master ORDER BY type, name").unwrap();
    let mut out: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect();
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    out.push(format!("version {version}"));
    for table in ["sessions", "usage_log", "routing_outcomes"] {
        let n: i64 = c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap();
        out.push(format!("{table} {n}"));
    }
    out.join("\n")
}

#[test]
fn old_database_upgrades_with_rows_kept() {
    let (_dir, _path, db) = upgraded();
    let answers = strings(&db, "SELECT id FROM judge_answers ORDER BY id");
    assert_eq!(answers, ["a-fallback", "a-laya", "a-remote"]);
    for id in ["a-laya", "a-remote", "a-fallback"] {
        let joined = strings(&db, &format!("SELECT {ANSWER_JOINED} FROM judge_answers WHERE id = '{id}'"));
        assert_eq!(joined, [ANSWER_EXPECTED], "a column of {id} was lost or changed by the rebuild");
    }
    assert_eq!(strings(&db, "SELECT CAST(judge_difficulty AS TEXT) FROM routing_outcomes WHERE id = 'r1'"), ["0.75"]);
    assert_eq!(strings(&db, "SELECT role FROM usage_log WHERE id = 'u1'"), ["worker"]);
    assert_eq!(strings(&db, "SELECT input || '/' || understanding FROM prompts WHERE id = 'd-old'"), ["the wombat prompt from before/about wombats"]);
    let indexes = strings(&db, "SELECT name FROM sqlite_master WHERE type = 'index' AND name IN ('judge_answers_use', 'judge_answers_cache', 'prompts_session_turn') ORDER BY name");
    assert_eq!(indexes, ["judge_answers_cache", "judge_answers_use", "prompts_session_turn"]);
}

#[test]
fn laya_value_becomes_scripted() {
    let (_dir, _path, db) = upgraded();
    assert_eq!(
        strings(&db, "SELECT id || '=' || judge FROM judge_answers ORDER BY id"),
        ["a-fallback=fallback", "a-laya=scripted", "a-remote=remote"]
    );
}

#[test]
fn check_accepts_scripted_and_refuses_laya() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let put = |id: &'static str, judge: &'static str| db.write(move |tx| Ok(tx.execute_batch(&answer_sql("judge_answers", id, judge))?));
    put("n-scripted", "scripted").unwrap();
    put("n-remote", "remote").unwrap();
    put("n-fallback", "fallback").unwrap();
    assert!(put("n-laya", "laya").is_err(), "the CHECK of judge_answers still accepts `laya`");
    assert_eq!(count(&db, "SELECT count(*) FROM judge_answers".into()), 3);
}

#[test]
fn routing_column_renamed() {
    let (_dir, _path, db) = upgraded();
    let cols = columns(&db, "routing_outcomes");
    assert!(cols.contains(&"judge_difficulty".to_string()), "{cols:?}");
    assert!(!cols.contains(&"laya_difficulty".to_string()), "{cols:?}");
    assert_eq!(strings(&db, "SELECT CAST(judge_difficulty AS TEXT) FROM routing_outcomes"), ["0.75"]);
}

#[test]
fn usage_role_column() {
    let (_dir, _path, db) = upgraded();
    let cols = columns(&db, "usage_log");
    assert!(cols.contains(&"role".to_string()), "{cols:?}");
    assert!(!cols.contains(&"agent_type".to_string()), "{cols:?}");
    assert_eq!(strings(&db, "SELECT id || '=' || coalesce(role, 'none') FROM usage_log ORDER BY id"), ["u1=worker", "u2=reviewer", "u3=none"]);
}

#[test]
fn prompts_table_search_works() {
    let (_dir, _path, db) = upgraded();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d-new', 's1', 2, 'a fresh zanzibar prompt', 'about zanzibar', 2, 2)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let found = |term: &str| count(&db, format!("SELECT count(*) FROM prompts_fts WHERE prompts_fts MATCH '{term}'"));
    assert_eq!(found("zanzibar"), 1, "the new row is not in the full-text index");
    assert_eq!(found("wombat*"), 1, "the old row is not in the full-text index");
    let recalled = |id: &str| count(&db, format!("SELECT count(*) FROM recall_rows WHERE id = 'dec:{id}'"));
    assert_eq!(recalled("d-new"), 1, "the recall trigger did not index the new row");
    assert_eq!(recalled("d-old"), 1, "the old row left the recall index");
    db.write(|tx| {
        tx.execute("UPDATE prompts SET input = 'now about quokkas', understanding = 'quokkas only' WHERE id = 'd-new'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!((found("zanzibar"), found("quokkas")), (0, 1), "the update trigger keeps the index in step");
}

#[test]
fn no_old_name_left_in_the_schema() {
    let (_dir, _path, upgraded_db) = upgraded();
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh_db = Db::open(&fresh_dir.path().join("teff.db")).unwrap();
    for db in [&upgraded_db, &fresh_db] {
        let objects = strings(db, "SELECT type || ' ' || name || ' ' || coalesce(sql, '') FROM sqlite_master");
        for object in &objects {
            let lower = object.to_lowercase();
            for old in OLD_NAMES {
                assert!(!lower.contains(old), "`{old}` is still in the schema: {object}");
            }
        }
        let tables = strings(db, "SELECT name FROM sqlite_master WHERE type = 'table'");
        assert!(!tables.contains(&"decisions".to_string()), "the table `decisions` still exists");
        assert!(tables.contains(&"judge_answers".to_string()) && tables.contains(&"prompts".to_string()), "{tables:?}");
    }
}

#[test]
fn backup_copy_before_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let before = build_old(&path);
    drop(Db::open(&path).unwrap());
    let copy = bak(&path);
    assert!(copy.is_file(), "{} was not written", copy.display());
    let c = Connection::open(&copy).unwrap();
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, before as i64, "the copy holds the schema after the upgrade");
    let old_tables: i64 = c
        .query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name IN ('laya_answers', 'decisions')", [], |r| r.get(0))
        .unwrap();
    assert_eq!(old_tables, 2, "the copy lacks the old tables");
    let rows: i64 = c.query_row("SELECT count(*) FROM laya_answers", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 3, "the copy lacks the old rows");
}

#[test]
fn backup_keeps_the_newest_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let before = build_old(&path);
    let copy = bak(&path);
    std::fs::write(&copy, b"a stale copy from an earlier upgrade").unwrap();
    drop(Db::open(&path).unwrap());
    let bytes = std::fs::read(&copy).unwrap();
    assert!(bytes.starts_with(b"SQLite format 3"), "the stale copy was not replaced");
    let c = Connection::open(&copy).unwrap();
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, before as i64);
    let baks = std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".bak")).count();
    assert_eq!(baks, 1, "more than one copy is kept");
}

#[test]
fn no_backup_for_new_or_current_database() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("fresh").join("teff.db");
    let db = Db::open(&fresh).unwrap();
    assert!(strings(&db, "SELECT name FROM sqlite_master WHERE type = 'table'").contains(&"prompts".to_string()), "a new database holds the new names");
    drop(db);
    assert!(!bak(&fresh).exists(), "a new database made a copy");
    drop(Db::open(&fresh).unwrap());
    assert!(!bak(&fresh).exists(), "an up-to-date database made a copy");

    let old = dir.path().join("old").join("teff.db");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    build_old(&old);
    drop(Db::open(&old).unwrap());
    assert!(bak(&old).exists(), "the upgrade made no copy");
    std::fs::remove_file(bak(&old)).unwrap();
    drop(Db::open(&old).unwrap());
    assert!(!bak(&old).exists(), "an up-to-date database made a copy");
}

#[test]
fn reopen_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    build_old(&path);
    drop(Db::open(&path).unwrap());
    let copy = bak(&path);
    let (file_before, copy_before) = (snapshot(&path), std::fs::read(&copy).expect("the upgrade made no copy"));
    drop(Db::open(&path).unwrap());
    assert_eq!(snapshot(&path), file_before, "a second open changed the database");
    assert_eq!(std::fs::read(&copy).unwrap(), copy_before, "a second open changed the copy");
}

#[test]
fn rows_api_uses_the_new_names() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let usage = Usage { id: "u9".into(), session_id: "s1".into(), turn: 1, provider: "p".into(), model_requested: "m".into(), agent_type: Some("worker".into()), ..Usage::default() };
    let prompt = Decision { id: "d9".into(), session_id: "s1".into(), turn: 1, input: "round trip".into(), understanding: Some("a round trip".into()), created_at: now_ms(), updated_at: now_ms() };
    let (u, p) = (usage.clone(), prompt.clone());
    db.write(move |tx| {
        rows::insert_session(tx, &session())?;
        rows::insert_usage(tx, &u)?;
        rows::insert_decision(tx, &p)
    })
    .unwrap();
    assert_eq!(db.read(|c| rows::usage(c, "s1")).unwrap(), vec![usage]);
    assert_eq!(db.read(|c| rows::decisions(c, "s1")).unwrap(), vec![prompt]);
    assert_eq!(strings(&db, "SELECT role FROM usage_log WHERE id = 'u9'"), ["worker"], "usage rows are stored under `role`");
    assert_eq!(strings(&db, "SELECT id FROM prompts"), ["d9"], "prompt rows are stored in `prompts`");
}
