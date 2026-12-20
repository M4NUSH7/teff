//! Migration 0015 and the sink's tier records (phase 12 unit 01).

use std::sync::Arc;
use teff_core::gate::DecisionSink;
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{JudgeReply, JudgeUsage};
use teff_store::Db;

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
