//! The 47-W3 review fixes: the eval never writes, brace and dot globs reach rows, a why with no keywords is unchecked (47-26).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use support::*;
use teff_core::config::{Config, HarnessCell, Instructions, RecallWeights, Settings, TrustState, Workflow};
use teff_core::memory::candidates;
use teff_core::memory::eval::{EvalSet, score_agentic};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::route::{AskKind, Routed, Scope};
use teff_core::memory::scribe::{self, ScribeSpan, SpanPrompt};
use teff_core::memory::tools::MemoryTools;
use teff_core::memory::{Filter, MemoryStore, Trust, VerifyState};
use teff_core::protocol::{CallId, Role, SessionId};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_core::tool::{AgentInfo, ToolCx, ToolProvider};
use teff_provider::Part;

const T0: i64 = 1_762_500_000_000;

fn settings() -> Arc<Settings> {
    Arc::new(Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    })
}

#[tokio::test]
async fn agentic_eval_never_writes_a_note() {
    const SET: &str = r#"
[[question]]
id = "q1"
category = "who"
text = "Which record covers the gold evidence"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["mem:gold"]
phrased_by = "author"
"#;
    let (tmp, db) = open_db();
    let root = tmp.path().join("project");
    let folder = tmp.path().join("folder");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    session(&db, "eval-test", None, "orchestrator");
    let settings = settings();
    let agent = AgentInfo { role: Role::Orchestrator, depth: 0, writes: false, mcp: Vec::new(), skills: None };
    let tools = MemoryTools::new(db.clone(), root.clone(), settings.clone()).tools(&agent);
    let (_, cancel) = tokio::sync::watch::channel(false);
    let cx = ToolCx {
        session: SessionId::from("eval-test"),
        turn: 1,
        call: CallId("memory-call".into()),
        role: Role::Orchestrator,
        agent: None,
        root,
        folder,
        db: db.clone(),
        harness: HarnessCell::new(settings.config.harness),
        settings,
        index: None,
        write_set: None,
        cancel,
        access: None,
        jobs: None,
    };
    let set = EvalSet::parse(SET).unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "memory", json!({"op": "note", "text": "keep tokens short lived"}))]),
        text_reply("no record"),
    ]);
    tokio::time::timeout(Duration::from_secs(5), score_agentic(&set, 1, &provider, "scripted-1", &tools, &cx))
        .await
        .unwrap()
        .unwrap();
    let requests = provider.requests();
    let result = requests
        .iter()
        .flat_map(|r| r.messages.iter())
        .flat_map(|m| m.parts.iter())
        .find_map(|p| match p {
            Part::ToolResult { id, content, is_error } if id == "c1" => Some((content.clone(), *is_error)),
            _ => None,
        })
        .expect("the note call got a result");
    assert_eq!(result, ("the eval runs only ask and open".to_string(), true));
    assert!(MemoryStore::new(db).list(&Filter::default()).unwrap().is_empty(), "no new row");
}

fn row(id: &str, path: &str) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind: RecallKind::Memory,
        at: T0,
        line: format!("line of {id}"),
        body: String::new(),
        keys: Keys { path: path.into(), ..Keys::default() },
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(T0),
        valid_to: None,
    }
}

fn paths_found(paths: &[&str]) -> Vec<String> {
    let (_tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    index.upsert(&row("mem:a", "src/a/x.rs")).unwrap();
    index.upsert(&row("mem:b", "src/b/y.rs")).unwrap();
    let scope = Scope { paths: paths.iter().map(|p| p.to_string()).collect(), ..Scope::default() };
    let routed = Routed { kind: AskKind::Lookup, scope, in_scope: true };
    let mut ids = candidates::gather(&index, &db, &routed, "").unwrap().ids;
    ids.sort();
    ids
}

#[test]
fn path_channel_reads_brace_and_dot_globs() {
    assert_eq!(paths_found(&["src/{a,b}/*.rs"]), ["mem:a", "mem:b"]);
    assert_eq!(paths_found(&["./src/a/*.rs"]), ["mem:a"]);
    assert_eq!(paths_found(&["src\\a\\*.rs"]), ["mem:a"]);
}

fn span(text: &str) -> ScribeSpan {
    ScribeSpan {
        session: SessionId::from("s1"),
        turns: vec![3],
        prompts: vec![SpanPrompt { decision_id: "d3".into(), turn: 3, text: text.into() }],
        facts: Vec::new(),
        diff: Vec::new(),
        paths: Vec::new(),
        last_decision: Some("d3".into()),
    }
}

#[tokio::test]
async fn why_without_keywords_is_unchecked() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let text = json!({ "rows": [
        { "type": "decision", "content": "Keep the cache", "why": "it was not for them", "supersedes": null },
        { "type": "decision", "content": "Adopt tracing spans", "why": "quarterly planning meeting outcome", "supersedes": null },
    ] })
    .to_string();
    let (_script, models) = models(&[text.as_str()]);
    let report = scribe::run_scribe(&models, &store, &span("we moved the cache to redis"), &[], None).await.unwrap();
    assert_eq!((report.created, report.unverified), (2, 1));
    let all = store.list(&Filter::default()).unwrap();
    let state = |content: &str| all.iter().find(|m| m.content == content).unwrap().verify;
    assert_eq!(state("Keep the cache"), VerifyState::Unchecked);
    assert_eq!(state("Adopt tracing spans"), VerifyState::Unverified);
}
