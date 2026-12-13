//! Migration 0015 and the sink's tier records (phase 12 unit 01).

use std::path::Path;
use std::sync::Arc;
use teff_core::gate::DecisionSink;
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{AnswerMeta, JudgeReply, JudgeUsage, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::Db;

// The first fourteen entries of the project list, in list order.
const V14: [&str; 14] = [
    include_str!("../../../teff-store/src/migrations/0001_core.sql"),
    include_str!("../../../teff-store/src/migrations/0002_code_index.sql"),
    include_str!("../../../teff-store/src/migrations/0003_turns.sql"),
    include_str!("../../../teff-store/src/migrations/0004_sot.sql"),
    include_str!("../../../teff-store/src/migrations/0010_mcp.sql"),
    include_str!("../../../teff-store/src/migrations/0012_cache_miss.sql"),
    include_str!("../../../teff-store/src/migrations/0005_gate.sql"),
    include_str!("../../../teff-store/src/migrations/0008_memory.sql"),
    include_str!("../../../teff-store/src/migrations/0011_context.sql"),
    include_str!("../../../teff-store/src/migrations/0006_routing.sql"),
    include_str!("../../../teff-store/src/migrations/0013_usage_detail.sql"),
    include_str!("../../../teff-store/src/migrations/0007_subagents.sql"),
    include_str!("../../../teff-store/src/migrations/0014_orchestrators.sql"),
    include_str!("../../../teff-store/src/migrations/0009_skills.sql"),
];

type JudgedRow = (String, String, Option<String>, Option<String>, Option<i64>);

fn question() -> Question {
    Question { kind: Kind::Noul, text: "in scope?".into(), options: vec![] }
}

fn answer() -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Noul(true), checkpoint: "model-x".into(), cached: false }
}

fn version_14(path: &Path) {
    let c = rusqlite::Connection::open(path).unwrap();
    for sql in V14 {
        c.execute_batch(sql).unwrap();
    }
    for (id, checkpoint) in [("old-scripted", "typed-decisions"), ("old-none", "none")] {
        c.execute(
            "INSERT INTO laya_answers (id,session_id,use_no,card_sha,card,question,kind,options,
            probabilities,decoded,checkpoint,cached,created_at)
            VALUES (?1,NULL,3,'sha','card','q','noul','[]','[]','\"unknown\"',?2,0,1)",
            [id, checkpoint],
        )
        .unwrap();
    }
    c.pragma_update(None, "user_version", 14).unwrap();
}

fn judge_of(db: &Db, id: &str) -> String {
    let id = id.to_string();
    db.read(move |c| Ok(c.query_row("SELECT judge FROM judge_answers WHERE id=?1", [id], |r| r.get(0))?)).unwrap()
}

#[test]
fn migration_15_tags_old_rows_and_stores_new_tier_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    version_14(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    assert_eq!(judge_of(&db, "old-scripted"), "scripted");
    assert_eq!(judge_of(&db, "old-none"), "fallback");

    let sink = DecisionSink::new(db.clone());
    let meta = AnswerMeta {
        tier: Tier::Remote,
        provider: Some("prov".into()),
        model: Some("remote-model".into()),
        context_sha: Some("abc".into()),
        latency_ms: Some(42),
        cascade: None,
    };
    sink.record_judged(Use::Scope, &Card { text: "card".into() }, &question(), &answer(), &meta);
    sink.record(Use::Scope, &Card { text: "plain".into() }, &question(), &answer());
    db.flush().unwrap();
    let rows: Vec<JudgedRow> = db
        .read(|c| {
            let mut s = c.prepare(
                "SELECT card, judge, judge_model, context_sha, latency_ms FROM judge_answers
                WHERE id NOT LIKE 'old-%' ORDER BY card",
            )?;
            Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                .collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("card".into(), "remote".into(), Some("remote-model".into()), Some("abc".into()), Some(42)),
            ("plain".into(), "scripted".into(), None, None, None),
        ]
    );

    let version: i64 = db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap();
    let files = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "sql"))
        .count();
    assert_eq!(version, files as i64);
}

fn reply() -> JudgeReply {
    JudgeReply {
        answers: vec![],
        usage: Some(JudgeUsage { input_tokens: 120, output_tokens: 8, cost_usd: Some(0.0042) }),
        provider: "prov".into(),
        model: "remote-model".into(),
        latency_ms: 310,
    }
}

type UsageRow = (String, String, String, i64, i64, Option<f64>, Option<i64>, String);

fn usage_rows(db: &Db) -> Vec<UsageRow> {
    db.read(|c| {
        let mut s = c.prepare(
            "SELECT role, provider, model_requested, input, output, cost_usd, latency_ms, outcome
            FROM usage_log",
        )?;
        Ok(s.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
        })?
        .collect::<Result<_, _>>()?)
    })
    .unwrap()
}

#[test]
fn usage_writes_one_judge_row_with_a_session_and_none_without() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let sink = DecisionSink::new(db.clone());
    sink.usage(Use::Scope, &reply());
    db.flush().unwrap();
    assert!(usage_rows(&db).is_empty());

    db.submit(|tx| {
        tx.execute(
            "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
            VALUES ('s1','orchestrator','auto','efficient',0,0)",
            [],
        )?;
        Ok(())
    });
    sink.session("s1");
    sink.usage(Use::Scope, &reply());
    db.flush().unwrap();
    assert_eq!(
        usage_rows(&db),
        vec![("judge".into(), "prov".into(), "remote-model".into(), 120, 8, Some(0.0042), Some(310), "ok".into())]
    );
}
