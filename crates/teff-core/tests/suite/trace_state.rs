//! The per-turn state row: fingerprints, the engine call, and prefix-change detection.

use crate::loop_common;

use std::sync::Arc;

use loop_common::*;
use serde_json::json;
use teff_core::context::{Prefix, PrefixPiece};
use teff_core::engine::EngineBuilder;
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{ContextCategory, Event, Op, OutputStyle, Role, SessionId, TextKind};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply};
use teff_core::trace::state::{
    ChangeKind, PrefixChange, TurnState, prefix_changes, prefix_fingerprint, turn_states,
};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ProviderError, ToolSpec, Usage};

fn prefix() -> Prefix {
    Prefix {
        system: "system text".into(),
        tools: vec![
            ToolSpec {
                name: "read".into(),
                description: "Reads a file.".into(),
                schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            },
            ToolSpec {
                name: "edit".into(),
                description: "Edits a file.".into(),
                schema: json!({"type": "object"}),
            },
        ],
        session: "session text".into(),
        project: "project text".into(),
        pieces: vec![
            PrefixPiece { category: ContextCategory::System, tokens: 10 },
            PrefixPiece { category: ContextCategory::Instructions, tokens: 5 },
        ],
    }
}

#[test]
fn fingerprints_follow_the_blocks_they_cover() {
    let base = prefix_fingerprint(&prefix());
    assert_eq!(base, prefix_fingerprint(&prefix()));
    assert_eq!(base.tokens, 15);
    assert_eq!(base.prefix_sha.len(), 64);
    assert!(base.prefix_sha.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    let edits: [fn(&mut Prefix); 3] = [
        |p| p.system.push('x'),
        |p| p.session.push('x'),
        |p| p.project.push('x'),
    ];
    for edit in edits {
        let mut p = prefix();
        edit(&mut p);
        let f = prefix_fingerprint(&p);
        assert_ne!(f.prefix_sha, base.prefix_sha);
        assert_eq!(f.tools_sha, base.tools_sha);
    }

    let mut p = prefix();
    p.tools[0].schema = json!({"type": "object", "properties": {"path": {"type": "number"}}});
    let f = prefix_fingerprint(&p);
    assert_ne!(f.tools_sha, base.tools_sha);
    assert_eq!(f.prefix_sha, base.prefix_sha);

    let mut p = prefix();
    p.system = "system tex".into();
    p.session = "tsession text".into();
    assert_ne!(prefix_fingerprint(&p).prefix_sha, base.prefix_sha, "the length prefix separates adjacent strings");
}

/// `StaticModels` that also name a model and an effort.
struct Named(StaticModels);

impl Models for Named {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.0.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.0.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.0.price(key, usage)
    }

    fn current(&self, _role: Role) -> Option<ModelKey> {
        Some(StaticModels::key())
    }

    fn effort(&self, _role: Role) -> Option<Effort> {
        Some(Effort::High)
    }
}

fn named(script: &ScriptedProvider) -> impl FnOnce(&mut EngineBuilder) + Send + 'static {
    let script = script.clone();
    move |b: &mut EngineBuilder| {
        b.models(Arc::new(Named(StaticModels::new(Arc::new(script)))));
    }
}

async fn rows_after(env: &Env, session: &SessionId) -> Vec<TurnState> {
    turn_states(&env.db(), session).unwrap()
}

#[tokio::test]
async fn trace_state_two_turns_write_two_rows_with_the_settings() {
    let env = Env::new();
    env.without_plan();
    let script = ScriptedProvider::new(vec![text_reply("1"), text_reply("2")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        teff_core::session::Approvals::Interactive,
        named(&script),
    );
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "one").await;
    run_turn(&mut front, "two").await;
    finish(front, handle).await;

    let rows = rows_after(&env, &session).await;
    assert_eq!(rows.iter().map(|r| r.turn).collect::<Vec<_>>(), vec![1, 2]);
    for row in &rows {
        assert_eq!(row.role, "orchestrator");
        assert_eq!(row.mode, "manual");
        assert_eq!(row.output_style, "efficient");
        assert!(!row.plan_enforce);
        assert_eq!(row.model.as_deref(), Some("scripted/scripted-1"));
        assert_eq!(row.effort.as_deref(), Some("high"));
        assert_eq!(row.prefix_sha.len(), 64);
        assert_eq!(row.tools_sha.len(), 64);
        assert_eq!(row.settings_sha.len(), 64);
        assert!(row.created_ms > 0);
        assert_eq!(row.harness, json!({}));
    }
    assert_eq!(rows[0].settings_sha, rows[1].settings_sha);
}

#[tokio::test]
async fn live_harness_controls_are_recorded_per_turn_and_shown_in_trace_and_stats() {
    use std::time::{Duration, SystemTime};
    use teff_core::config::Harness;
    use teff_core::stats::{self, Query, Scope, Source, Window};
    let env = Env::new();
    env.without_plan();
    let script = ScriptedProvider::new(vec![text_reply("one"), text_reply("two"), text_reply("three")]);
    let (send, receive) = std::sync::mpsc::channel();
    let (mut front, handle) = engine_with(&env.root, script, teff_core::session::Approvals::DenyAll, move |b| {
        send.send(b.harness(Harness::default())).unwrap();
    });
    let cell = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    let (session, _) = tokio::time::timeout(Duration::from_secs(15), started(&mut front)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), run_turn(&mut front, "one")).await.unwrap();
    let mut controls = cell.get();
    controls.cut = false;
    controls.prompt.sot = false;
    cell.set(controls);
    tokio::time::timeout(Duration::from_secs(15), run_turn(&mut front, "two")).await.unwrap();
    cell.set(Harness::default());
    tokio::time::timeout(Duration::from_secs(15), run_turn(&mut front, "three")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), finish(front, handle)).await.unwrap();
    let db = Arc::new(env.db());
    let rows = turn_states(&db, &session).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].harness, json!({}));
    assert_eq!(rows[1].harness, json!({"cut":false,"prompt":{"sot":false}}));
    assert_eq!(rows[2].harness, json!({}));
    let trace = teff_core::trace::collect::collect(&db, &session, &env.root).unwrap();
    assert!(trace.timeline.iter().any(|entry| entry.text.contains("harness={\"cut\":false,\"prompt\":{\"sot\":false}}")));
    let sources = [Source { project: "fixture".into(), db, settings: None }];
    let report = stats::report(&sources, &Query { scope: Scope::Session(session), window: Window::All, now: SystemTime::now() }, &tools_common_settings()).unwrap();
    let export = stats::json(&report, &[]);
    assert_eq!(export["harness"][1]["controls"], rows[1].harness);
}

fn tools_common_settings() -> teff_core::config::Settings {
    teff_core::config::Settings {
        config: teff_core::config::Config::default(), workflow: teff_core::config::Workflow::default(),
        instructions: teff_core::config::Instructions::default(), trust: teff_core::config::TrustState::NotNeeded, warnings: vec![],
    }
}

#[tokio::test]
async fn trace_state_plan_enforcement_follows_the_config() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("1")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script,
        teff_core::session::Approvals::Interactive,
        |_| {},
    );
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "one").await;
    finish(front, handle).await;
    let rows = rows_after(&env, &session).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].plan_enforce);
}

#[tokio::test]
async fn trace_state_no_usable_model_leaves_the_column_null_and_the_turn_runs() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("answer")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        teff_core::session::Approvals::Interactive,
        |_| {},
    );
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
    assert_eq!(script.requests().len(), 1, "the turn reached the provider");
    let rows = rows_after(&env, &session).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model, None);
    assert_eq!(rows[0].effort, None);
    assert_eq!(rows[0].branch, None, "the project is not a repository");
}

#[tokio::test]
async fn trace_state_a_rebuilt_prefix_shows_as_one_change() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("1"), text_reply("2"), text_reply("3")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        teff_core::session::Approvals::Interactive,
        |_| {},
    );
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "one").await;
    run_turn(&mut front, "two").await;
    front
        .ops
        .send(Op::SetOutputStyle { style: OutputStyle::Descriptive })
        .await
        .unwrap();
    run_turn(&mut front, "three").await;
    finish(front, handle).await;

    let rows = rows_after(&env, &session).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].prefix_sha, rows[1].prefix_sha);
    assert_eq!(rows[0].tools_sha, rows[1].tools_sha);
    assert_eq!(rows[0].prefix_tokens, rows[1].prefix_tokens);
    assert!(prefix_changes(&rows[..2]).is_empty());
    assert_eq!(rows[2].output_style, "descriptive");
    assert_ne!(rows[1].prefix_sha, rows[2].prefix_sha);
    assert_eq!(rows[1].tools_sha, rows[2].tools_sha);
    assert_eq!(prefix_changes(&rows), vec![PrefixChange { turn: 3, kind: ChangeKind::Prefix }]);
}

fn row(turn: u32, prefix: &str, tools: &str) -> TurnState {
    TurnState {
        session: SessionId("s".into()),
        turn,
        created_ms: 0,
        role: "orchestrator".into(),
        mode: "manual".into(),
        model: None,
        effort: None,
        output_style: "efficient".into(),
        plan_enforce: true,
        git_push: None,
        branch: None,
        context_used: None,
        prefix_sha: prefix.into(),
        tools_sha: tools.into(),
        prefix_tokens: 0,
        settings_sha: String::new(),
        harness: json!({}),
    }
}

#[test]
fn prefix_changes_covers_every_kind() {
    let cases: Vec<(Vec<TurnState>, Vec<PrefixChange>)> = vec![
        (vec![row(1, "a", "t"), row(2, "b", "t")], vec![PrefixChange { turn: 2, kind: ChangeKind::Prefix }]),
        (vec![row(1, "a", "t"), row(2, "a", "u")], vec![PrefixChange { turn: 2, kind: ChangeKind::Tools }]),
        (vec![row(1, "a", "t"), row(2, "b", "u")], vec![PrefixChange { turn: 2, kind: ChangeKind::Both }]),
        (vec![row(1, "a", "t"), row(2, "a", "t"), row(3, "a", "t")], vec![]),
        (
            vec![row(1, "a", "t"), row(2, "b", "t"), row(3, "b", "u"), row(4, "b", "u")],
            vec![
                PrefixChange { turn: 2, kind: ChangeKind::Prefix },
                PrefixChange { turn: 3, kind: ChangeKind::Tools },
            ],
        ),
        (vec![row(1, "a", "t")], vec![]),
        (vec![], vec![]),
    ];
    for (rows, expected) in cases {
        assert_eq!(prefix_changes(&rows), expected);
    }
}

#[tokio::test]
async fn trace_state_the_event_comes_first_and_the_write_is_queued() {
    let source = include_str!("../../src/trace/state.rs");
    assert!(source.contains("shared.db.submit("), "the row goes through the queued writer");
    assert!(!source.contains(".write("), "and never waits on a write");
    let engine = include_str!("../../src/engine.rs");
    let emitted = engine.find("Event::TurnStarted {").unwrap();
    let call = engine.find("crate::trace::state::record_turn_state(&shared, &st, number);").unwrap();
    let hooks = engine[emitted..].find("HookEvent::UserPrompt").unwrap() + emitted;
    assert!(emitted < call && call < hooks, "the call sits between the event and the hooks");

    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script,
        teff_core::session::Approvals::Interactive,
        |_| {},
    );
    started_session(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_starts_the_turn(&events);
}

/// Only the command list, the orchestrators list and the missing-manifest finding may precede `TurnStarted`.
fn assert_starts_the_turn(events: &[Event]) {
    let start = events.iter().position(|e| matches!(e, Event::TurnStarted { .. })).unwrap();
    assert!(
        events[..start].iter().all(|e| matches!(
            e,
            Event::CommandList { .. }
                | Event::Orchestrators { .. }
                | Event::Text { kind: TextKind::Finding, .. }
        )),
        "{events:?}"
    );
}

async fn started_session(front: &mut teff_core::protocol::FrontEnd) -> SessionId {
    started(front).await.0
}

#[tokio::test]
async fn trace_state_does_not_change_the_events_of_a_turn() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script,
        teff_core::session::Approvals::Interactive,
        |_| {},
    );
    let session = started_session(&mut front).await;
    for text in ["a", "b"] {
        let events = run_turn(&mut front, text).await;
        let starts = events.iter().filter(|e| matches!(e, Event::TurnStarted { .. })).count();
        let ends = events.iter().filter(|e| matches!(e, Event::TurnEnded { .. })).count();
        assert_eq!((starts, ends), (1, 1));
        assert_starts_the_turn(&events);
        assert!(matches!(events.last(), Some(Event::TurnEnded { .. })));
        assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })));
    }
    finish(front, handle).await;
    let facts = teff_core::facts::Facts::new(Arc::new(env.db()));
    let turn_facts = facts.for_session(&session).unwrap();
    assert!(turn_facts.iter().all(|f| f.turn == 1 || f.turn == 2));
    assert_eq!(rows_after(&env, &session).await.len(), 2);
}
