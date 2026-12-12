//! Denied calls are not failures, and the failures view filters by path, age, version and later success (47-14).

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use serde_json::json;
use support::{open_db, session, summary};
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::builtin::FactWriter;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::failures::{FailureFilter, FailureRow, failures_view};
use teff_core::memory::{MemoryStore, mechanical_summary};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::testing::{ScriptedProvider, engine_pair, text_reply};
use teff_store::Db;

const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 86_400_000;

fn post_tool(status: ToolStatus, error: Option<&str>) -> HookEvent {
    HookEvent::PostTool {
        session: SessionId("s1".into()),
        turn: 1,
        call: CallId("c1".into()),
        role: Role::Implementor,
        tool: "edit".into(),
        input: json!({}),
        status,
        exit_code: Some(1),
        summary: None,
        error: error.map(str::to_string),
        paths: vec!["src/a.rs".into()],
        touched: Vec::new(),
        bytes_before: None,
        bytes_after: None,
        compression: None,
    }
}

async fn recorded(event: HookEvent) -> Vec<Fact> {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let facts = Arc::new(Facts::new(db));
    FactWriter::new(facts.clone()).run(&event).await;
    facts.for_turn(&SessionId("s1".into()), 1).unwrap().into_iter().map(|f| f.fact).collect()
}

#[tokio::test]
async fn denied_call_is_recorded_without_an_error() {
    let facts = recorded(post_tool(ToolStatus::Denied, Some("denied by policy"))).await;
    assert_eq!(facts.len(), 1);
    let fact = &facts[0];
    assert_eq!((fact.error.clone(), fact.exit_code), (None, None));
    let detail = fact.detail.clone().expect("detail");
    assert_eq!(detail["denied"], true);
    assert_eq!(detail["reason"], "denied by policy");
}

#[tokio::test]
async fn turn_with_only_a_denial_is_not_a_failure() {
    let facts = recorded(post_tool(ToolStatus::Denied, Some("denied by policy"))).await;
    assert_eq!(mechanical_summary(&facts).0, "INFO");
}

#[tokio::test]
async fn failed_call_is_still_a_failure() {
    let facts = recorded(post_tool(ToolStatus::Failed, Some("boom"))).await;
    assert_eq!(facts[0].error.as_deref(), Some("boom"));
    assert_eq!(mechanical_summary(&facts).0, "FAILURE");
}

#[tokio::test]
async fn turn_fact_carries_the_version() {
    let env = loop_common::Env::new();
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![text_reply("done")]));
    let (session, _) = loop_common::started(&mut front).await;
    loop_common::run_turn(&mut front, "hello").await;
    loop_common::finish(front, handle).await;
    let facts = Facts::new(Arc::new(env.db())).for_turn(&session, 1).unwrap();
    let turn = facts.iter().find(|f| f.fact.kind == FactKind::Turn).expect("turn fact");
    assert_eq!(turn.fact.detail.clone().unwrap()["version"], env!("CARGO_PKG_VERSION"));
}

/// One `turn_facts` row by SQL: a tool fact with `error`, or a turn fact with `detail`.
#[allow(clippy::too_many_arguments)]
fn fact(db: &Db, id: &str, session: &str, turn: u32, kind: &str, paths: &[&str], error: Option<&str>, detail: Option<&str>, at: i64) {
    let args = (id.to_string(), session.to_string(), turn, kind.to_string(), json!(paths).to_string(), error.map(str::to_string), detail.map(str::to_string), at);
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, paths, error, detail, created_at)
             VALUES (?1, ?2, ?3, (SELECT coalesce(max(seq), 0) + 1 FROM turn_facts WHERE session_id = ?2 AND turn = ?3), ?4, 'edit', ?5, ?6, ?7, ?8)",
            args,
        )?;
        Ok(())
    })
    .unwrap();
}

fn filter(paths: &[&str], days: u32, version: Option<&str>) -> FailureFilter {
    FailureFilter { paths: paths.iter().map(|p| p.to_string()).collect(), days, version: version.map(str::to_string), now_ms: NOW }
}

fn view(db: &Db, f: &FailureFilter) -> Vec<FailureRow> {
    db.flush().unwrap();
    failures_view(db, f).unwrap()
}

fn seeded() -> (tempfile::TempDir, Arc<Db>) {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    session(&db, "s2", None, "orchestrator");
    (tmp, db)
}

#[test]
fn view_filters_by_path_and_folder_prefix() {
    let (_tmp, db) = seeded();
    fact(&db, "f1", "s1", 1, "tool", &["src/a.rs"], Some("boom a"), None, NOW - DAY);
    fact(&db, "f2", "s1", 1, "tool", &["lib/b.rs"], Some("boom b"), None, NOW - DAY);
    let paths = |rows: Vec<FailureRow>| rows.into_iter().map(|r| r.path).collect::<Vec<_>>();
    assert_eq!(paths(view(&db, &filter(&["src/a.rs"], 30, None))), ["src/a.rs"]);
    assert_eq!(paths(view(&db, &filter(&["src/"], 30, None))), ["src/a.rs"]);
    assert!(view(&db, &filter(&["other.rs"], 30, None)).is_empty());
    let row = &view(&db, &filter(&["src/a.rs"], 30, None))[0];
    assert_eq!((row.turn_key.as_str(), row.tool.as_str(), row.error.as_str(), row.at), ("s1:1", "edit", "boom a", NOW - DAY));
}

#[test]
fn view_ignores_failures_older_than_the_window() {
    let (_tmp, db) = seeded();
    fact(&db, "f1", "s1", 1, "tool", &["src/a.rs"], Some("old"), None, NOW - 31 * DAY);
    assert!(view(&db, &filter(&["src/a.rs"], 30, None)).is_empty());
    assert_eq!(view(&db, &filter(&["src/a.rs"], 60, None)).len(), 1);
}

#[test]
fn view_ignores_other_versions_but_keeps_unversioned() {
    let (_tmp, db) = seeded();
    fact(&db, "t1", "s1", 1, "turn", &[], None, Some("{\"version\":\"0.1.0\"}"), NOW - DAY);
    fact(&db, "f1", "s1", 1, "tool", &["src/a.rs"], Some("from the old version"), None, NOW - DAY);
    fact(&db, "f2", "s2", 1, "tool", &["src/a.rs"], Some("from no version"), None, NOW - DAY);
    let rows = view(&db, &filter(&["src/a.rs"], 30, Some("0.2.0")));
    assert_eq!(rows.iter().map(|r| r.error.as_str()).collect::<Vec<_>>(), ["from no version"]);
    assert_eq!(rows[0].version, None);
    assert_eq!(view(&db, &filter(&["src/a.rs"], 30, Some("0.1.0"))).len(), 2, "the matching version keeps both");
}

#[test]
fn view_drops_failures_with_a_later_success_on_the_same_path() {
    let (_tmp, db) = seeded();
    fact(&db, "f1", "s1", 1, "tool", &["src/a.rs"], Some("boom"), None, NOW - 3 * DAY);
    fact(&db, "f2", "s1", 2, "tool", &["src/other.rs"], None, None, NOW - 2 * DAY);
    assert_eq!(view(&db, &filter(&["src/a.rs"], 30, None)).len(), 1, "a success elsewhere does not clear it");
    fact(&db, "f3", "s1", 3, "tool", &["src/a.rs"], None, None, NOW - DAY);
    assert!(view(&db, &filter(&["src/a.rs"], 30, None)).is_empty());
}

#[test]
fn view_dedupes_by_path_and_error() {
    let (_tmp, db) = seeded();
    fact(&db, "f1", "s1", 1, "tool", &["src/a.rs"], Some("same error"), None, NOW - 2 * DAY);
    fact(&db, "f2", "s2", 1, "tool", &["src/a.rs"], Some("same error"), None, NOW - DAY);
    fact(&db, "f3", "s2", 2, "tool", &["src/a.rs"], Some("another error"), None, NOW - 3 * DAY);
    let rows = view(&db, &filter(&["src/a.rs"], 30, None));
    assert_eq!(rows.iter().map(|r| r.error.as_str()).collect::<Vec<_>>(), ["same error", "another error"], "newest first, one per error");
    assert_eq!(rows[0].at, NOW - DAY);
}

#[test]
fn store_failures_still_returns_summaries() {
    let (_tmp, db) = seeded();
    summary(&db, "s1", 1, "FAILURE", "the parser test failed", &[], 1);
    summary(&db, "s1", 2, "SUCCESS", "fine", &[], 2);
    for turn in [1, 2] {
        fact(&db, &format!("p{turn}"), "s1", turn, "tool", &["src/parser.rs"], None, None, 0);
    }
    let store = MemoryStore::new(db);
    assert_eq!(store.failures(&["src/parser.rs".into()]).unwrap(), ["the parser test failed"]);
    assert_eq!(store.failures(&["src/".into()]).unwrap(), ["the parser test failed"]);
    assert!(store.failures(&["other.rs".into()]).unwrap().is_empty());
}
