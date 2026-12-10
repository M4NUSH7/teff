//! `utility::complete` and `complete_json`: one request, fenced JSON, one retry, no model.

use std::sync::Arc;

use serde::Deserialize;
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Role, SessionId};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_core::utility::{self, Recorder, UtilityError, unfence};
use teff_provider::fallback::ModelKey;
use teff_provider::{Part, ProviderError, Usage};
use teff_store::{Db, rows};

#[derive(Debug, Deserialize, PartialEq)]
struct Item {
    name: String,
}

fn models(replies: &[&str]) -> (ScriptedProvider, StaticModels) {
    let script = ScriptedProvider::new(replies.iter().map(|r| text_reply(r)).collect());
    (script.clone(), StaticModels::new(Arc::new(script)))
}

fn non_empty(list: &[Item]) -> Result<(), String> {
    if list.is_empty() { Err("empty list".into()) } else { Ok(()) }
}

async fn ask(m: &StaticModels) -> Result<Vec<Item>, UtilityError> {
    utility::complete_json(m, Role::Utility, "sys", "give items", 100, |l: &Vec<Item>| non_empty(l), None).await
}

#[tokio::test]
async fn complete_sends_one_request_without_tools_and_returns_the_text() {
    let (script, m) = models(&["hello there"]);
    let text = utility::complete(&m, Role::Utility, "be brief", "say hi", 64, None).await.unwrap();
    assert_eq!(text, "hello there");
    let reqs = script.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].tools.is_empty());
    assert_eq!(reqs[0].max_output, Some(64));
    assert!(matches!(&reqs[0].system[0], Part::Text(t) if t == "be brief"));
    assert!(matches!(&reqs[0].messages[0].parts[0], Part::Text(t) if t == "say hi"));
}

#[tokio::test]
async fn valid_json_is_parsed() {
    let (script, m) = models(&[r#"[{"name": "A"}]"#]);
    assert_eq!(ask(&m).await.unwrap(), [Item { name: "A".into() }]);
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn a_fenced_block_is_unwrapped() {
    let (_, m) = models(&["Here you go:\n```json\n[{\"name\": \"B\"}]\n```\nDone."]);
    assert_eq!(ask(&m).await.unwrap(), [Item { name: "B".into() }]);
    assert_eq!(unfence("```\n{}\n```"), "{}");
    assert_eq!(unfence("  {} "), "{}");
}

#[tokio::test]
async fn invalid_then_valid_is_retried_with_the_error() {
    let (script, m) = models(&["not json", "[]", r#"[{"name": "C"}]"#]);
    // The first answer fails to parse, the second validation: two calls, then Err.
    let first = ask(&m).await;
    assert!(matches!(&first, Err(UtilityError::Invalid { detail }) if detail == "empty list"), "{first:?}");
    let reqs = script.requests();
    assert_eq!(reqs.len(), 2);
    let retry = match &reqs[1].messages[0].parts[0] {
        Part::Text(t) => t.clone(),
        other => panic!("{other:?}"),
    };
    assert!(retry.starts_with("give items\n\nYour previous answer was rejected: not valid JSON"), "{retry}");

    let (script, m) = models(&["oops", r#"[{"name": "D"}]"#]);
    assert_eq!(ask(&m).await.unwrap(), [Item { name: "D".into() }]);
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn invalid_twice_is_an_error() {
    let (script, m) = models(&["nope", "still nope", "unused"]);
    assert!(matches!(ask(&m).await, Err(UtilityError::Invalid { .. })));
    assert_eq!(script.remaining(), 1, "exactly one retry");
}

struct NoModels;

impl Models for NoModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        Err(PickError::NoModel {
            role,
            hint: "no model is set for the utility role; pick one with /model".into(),
        })
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }
}

#[tokio::test]
async fn no_model_is_reported_with_its_hint() {
    let got = utility::complete_json(&NoModels, Role::Utility, "s", "p", 10, |l: &Vec<Item>| non_empty(l), None).await;
    match got {
        Err(UtilityError::NoModel { role, hint }) => {
            assert_eq!(role, Role::Utility);
            assert!(hint.contains("/model"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_recorder_writes_usage_log() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    let session = SessionId("s1".into());
    let row = rows::Session {
        id: session.0.clone(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: 0,
        updated_at: 0,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    };
    db.write(move |tx| rows::insert_session(tx, &row)).unwrap();
    let (script, m) = models(&["ok"]);
    let rec = Recorder {
        db: &db,
        session: &session,
        turn: 3,
    };
    utility::complete(&m, Role::Utility, "s", "p", 10, Some(rec)).await.unwrap();
    db.flush().unwrap();
    let rows = db.read(|c| rows::usage(c, "s1")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].turn, 3);
    assert_eq!(rows[0].model_requested, "scripted-1");
    assert_eq!(script.requests()[0].session.as_deref(), Some("s1"));
}
