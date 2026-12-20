//! Migration 0030: `laya_answers` becomes `judge_answers`, `laya_difficulty` becomes `judge_difficulty`, `decisions` becomes `prompts`, `usage_log.agent_type` becomes `role`; and `Db::open` keeps a `.bak` copy of a database it upgrades.

use teff_store::rows::{self, Decision, Session, Usage};
use teff_store::{Db, now_ms};

const OLD_NAMES: [&str; 4] = ["laya", "decisions_fts", "recall_decisions", "agent_type"];

/// The answer columns, in the order `answer_sql` fills them: every column of the table, with those added by later migrations.
const ANSWER_COLUMNS: &str = "id, session_id, use_no, card_sha, card, question, kind, options, probabilities, decoded, checkpoint, cached, gate_decision_id, created_at, judge, judge_model, context_sha, latency_ms, first_probabilities, \"cascade\", reviewer_model, source, question_sha";

/// One answer row with every column set.
fn answer_sql(table: &str, id: &str, judge: &str) -> String {
    format!(
        "INSERT INTO {table} ({ANSWER_COLUMNS}) VALUES ('{id}', 's1', 7, 'card-sha', 'the card', 'which?', 'choice', '[\"a\",\"b\"]', '[0.9,0.1]', 'a', 'full', 1, NULL, 11, '{judge}', 'model-x', 'ctx-sha', 42, '[0.8,0.2]', '[\"first\"]', 'model-y', 'google', 'q-sha')"
    )
}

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

fn strings(db: &Db, sql: &str) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare(sql)?;
        let out = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(out)
    })
    .unwrap()
}

fn count(db: &Db, sql: String) -> i64 {
    db.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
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
fn no_old_name_left_in_the_schema() {
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh_db = Db::open(&fresh_dir.path().join("teff.db")).unwrap();
    for db in [&fresh_db] {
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
