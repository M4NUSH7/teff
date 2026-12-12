//! Migration 0024 and the cascade columns of `judge_answers` (phase 32 unit 05).

use std::path::Path;
use std::sync::Arc;
use teff_core::gate::DecisionSink;
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{AnswerMeta, CascadeMeta, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::Db;

// The first twenty-three entries of the project list, in list order.
const V23: [&str; 23] = [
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
    include_str!("../../../teff-store/src/migrations/0015_judge.sql"),
    include_str!("../../../teff-store/src/migrations/0016_overrides.sql"),
    include_str!("../../../teff-store/src/migrations/0017_agent_messages.sql"),
    include_str!("../../../teff-store/src/migrations/0018_turn_state.sql"),
    include_str!("../../../teff-store/src/migrations/0019_batches.sql"),
    include_str!("../../../teff-store/src/migrations/0020_lineage.sql"),
    include_str!("../../../teff-store/src/migrations/0021_turn_state_harness.sql"),
    include_str!("../../../teff-store/src/migrations/0022_recall_index.sql"),
    include_str!("../../../teff-store/src/migrations/0023_memory_provenance.sql"),
];

type Cols = (Option<String>, Option<String>, Option<String>);

fn question() -> Question {
    Question { kind: Kind::Noul, text: "in scope?".into(), options: vec![] }
}

fn answer(p: f32, decoded: Decoded, checkpoint: &str) -> Answer {
    Answer { probabilities: vec![p], decoded, checkpoint: checkpoint.into(), cached: false }
}

fn version_23(path: &Path) {
    let c = rusqlite::Connection::open(path).unwrap();
    for sql in V23 {
        c.execute_batch(sql).unwrap();
    }
    c.execute(
        "INSERT INTO laya_answers (id,session_id,use_no,card_sha,card,question,kind,options,
        probabilities,decoded,checkpoint,cached,created_at,judge)
        VALUES ('old',NULL,2,'sha','card','q','noul','[]','[0.7]','{\"noul\":true}','remote-model',0,1,'remote')",
        [],
    )
    .unwrap();
    c.pragma_update(None, "user_version", 23).unwrap();
}

fn columns(db: &Db, card: &str) -> Cols {
    let card = card.to_string();
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT first_probabilities, cascade, reviewer_model FROM judge_answers WHERE card=?1",
            [card],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    })
    .unwrap()
}

fn record(sink: &DecisionSink, card: &str, a: &Answer, cascade: Option<CascadeMeta>) {
    let mut meta = AnswerMeta::new(Tier::Remote);
    meta.model = Some("judge-model".into());
    meta.cascade = cascade;
    sink.record_judged(Use::Coverage, &Card { text: card.into() }, &question(), a, &meta);
}

#[test]
fn migration_24_adds_three_nullable_columns_and_keeps_old_rows_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    version_23(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    let version: i64 = db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap();
    assert!(version >= 25, "{version}");
    assert_eq!(columns(&db, "card"), (None, None, None));
    let (probabilities, decoded): (String, String) = db
        .read(|c| Ok(c.query_row("SELECT probabilities, decoded FROM judge_answers WHERE id='old'", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap();
    assert_eq!((probabilities.as_str(), decoded.as_str()), ("[0.7]", "{\"noul\":true}"));
    let notnull: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('judge_answers')
                 WHERE name IN ('first_probabilities','cascade','reviewer_model') AND \"notnull\" = 0",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(notnull, 3);
}

#[test]
fn a_cascaded_answer_keeps_the_first_probabilities_and_names_the_reviewer() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let sink = DecisionSink::new(db.clone());
    // The row holds the final answer; the judge's own probabilities sit beside it.
    record(
        &sink,
        "resolved",
        &answer(1.0, Decoded::Noul(true), "reviewer-model"),
        Some(CascadeMeta { first_probabilities: vec![0.5], reviewer_model: Some("reviewer-model".into()), resolved: true }),
    );
    record(
        &sink,
        "unresolved",
        &answer(0.5, Decoded::Unknown, "judge-model"),
        Some(CascadeMeta { first_probabilities: vec![0.5], reviewer_model: Some("reviewer-model".into()), resolved: false }),
    );
    record(
        &sink,
        "failed",
        &answer(0.5, Decoded::Unknown, "judge-model"),
        Some(CascadeMeta { first_probabilities: vec![0.5], reviewer_model: Some(String::new()), resolved: false }),
    );
    record(
        &sink,
        "confident",
        &answer(0.95, Decoded::Noul(true), "judge-model"),
        Some(CascadeMeta { first_probabilities: vec![0.95], reviewer_model: None, resolved: false }),
    );
    db.flush().unwrap();
    assert_eq!(
        columns(&db, "resolved"),
        (Some("[0.5]".into()), Some("reviewer".into()), Some("reviewer-model".into()))
    );
    assert_eq!(
        columns(&db, "unresolved"),
        (Some("[0.5]".into()), Some("unresolved".into()), Some("reviewer-model".into()))
    );
    assert_eq!(columns(&db, "failed"), (Some("[0.5]".into()), Some("unresolved".into()), None));
    assert_eq!(columns(&db, "confident"), (Some("[0.95]".into()), None, None));
    let (probabilities, decoded, checkpoint): (String, String, String) = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT probabilities, decoded, checkpoint FROM judge_answers WHERE card='resolved'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!(
        (probabilities.as_str(), decoded.as_str(), checkpoint.as_str()),
        ("[1.0]", "{\"noul\":true}", "reviewer-model")
    );
}

#[test]
fn an_answer_without_cascade_meta_has_all_three_null() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let sink = DecisionSink::new(db.clone());
    let mut meta = AnswerMeta::new(Tier::Scripted);
    meta.cascade = None;
    sink.record_judged(Use::Coverage, &Card { text: "scripted".into() }, &question(), &answer(0.2, Decoded::Noul(false), "scripted"), &meta);
    sink.record(Use::Coverage, &Card { text: "plain".into() }, &question(), &answer(0.2, Decoded::Noul(false), "scripted"));
    db.flush().unwrap();
    assert_eq!(columns(&db, "scripted"), (None, None, None));
    assert_eq!(columns(&db, "plain"), (None, None, None));
}

#[test]
fn the_sink_reports_its_session_to_the_asker() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let sink = DecisionSink::new(db);
    assert_eq!(sink.session_id(), None);
    sink.session("s1");
    assert_eq!(sink.session_id().as_deref(), Some("s1"));
}
