//! What the agent loop and the utility recorder write to `usage_log` for each model call: an ok
//! call, a call after a 429 retry, a fallback call, a failed call, a cancelled call, and none
//! for a call that never reaches a model.

use crate::loop_common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use loop_common::*;
use serde_json::json;
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, WireFormat, Workflow};
use teff_core::models::{Models, PickError, Picked, RoleModels};
use teff_core::providers::registry;
use teff_core::protocol::{Event, Op, Role, SessionId};
use teff_core::testing::{ScriptedProvider, StaticModels, Step, engine_with, text_reply};
use teff_core::utility::{self, Recorder};
use teff_provider::fallback::ModelKey;
use teff_provider::{Provider, ProviderError, Secret, StreamEvent, Usage};
use teff_store::rows;

/// `StaticModels` with a price, a switch for "this answer came from a fallback" and one for
/// "no model for this role".
struct Rec {
    inner: StaticModels,
    fallback: AtomicBool,
    no_model: AtomicBool,
}

impl Rec {
    fn new(provider: ScriptedProvider) -> Arc<Rec> {
        Arc::new(Rec {
            inner: StaticModels::new(Arc::new(provider)),
            fallback: AtomicBool::new(false),
            no_model: AtomicBool::new(false),
        })
    }
}

impl Models for Rec {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        if self.no_model.load(Ordering::SeqCst) {
            return Err(PickError::NoModel { role, hint: "no model".into() });
        }
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    /// Per token: input 0.001, output 0.002, cache read 0.0001, cache write 0.00125.
    fn price(&self, _key: &ModelKey, u: &Usage) -> Option<f64> {
        Some(
            u.input as f64 * 0.001
                + u.output as f64 * 0.002
                + u.cache_read as f64 * 0.0001
                + u.cache_write as f64 * 0.00125,
        )
    }

    fn is_fallback(&self, _role: Role, _key: &ModelKey) -> bool {
        self.fallback.load(Ordering::SeqCst)
    }
}

fn usage_rows(env: &Env, session: &SessionId) -> Vec<rows::Usage> {
    let db = env.db();
    db.read(|c| rows::usage(c, &session.0)).unwrap()
}

fn near(a: Option<f64>, b: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() < 1e-9)
}

#[tokio::test]
async fn each_kind_of_model_call_leaves_one_row_with_its_detail() {
    let env = Env::new();
    let script = ScriptedProvider::steps(vec![
        // 1: ok
        Step::Respond(text_reply("one")),
        // 2: a 429, then ok
        Step::Fail(ProviderError::RateLimited { reset: None }),
        Step::Respond(text_reply("two")),
        // 3: ok, answered by a fallback model
        Step::Respond(text_reply("three")),
        // 4: a 500
        Step::Fail(ProviderError::Server { status: 500 }),
        // 5: cancelled while streaming
        Step::Hang(vec![StreamEvent::TextDelta("partial".into())]),
    ]);
    let models = Rec::new(script);
    let shared = models.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), teff_core::session::Approvals::Interactive, move |b| {
        b.models(shared);
    });
    let (session, _) = started(&mut front).await;

    run_turn(&mut front, "ok").await;
    run_turn(&mut front, "after a 429").await;
    models.fallback.store(true, Ordering::SeqCst);
    run_turn(&mut front, "fallback").await;
    models.fallback.store(false, Ordering::SeqCst);
    run_turn(&mut front, "fails").await;
    prompt(&mut front, "cancel").await;
    until(&mut front, |e| matches!(e, Event::Text { text, .. } if text == "partial")).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    // a call that never reaches a model writes no row
    models.no_model.store(true, Ordering::SeqCst);
    run_turn(&mut front, "no model").await;
    finish(front, handle).await;

    let rows = usage_rows(&env, &session);
    let by_turn = |turn: i64| rows.iter().filter(|r| r.turn == turn).collect::<Vec<_>>();
    assert_eq!(rows.len(), 5, "one row per call, none for no_model: {rows:#?}");
    // default usage: input 100 output 10 cache read 50 write 5 reasoning 2
    let cost = 100.0 * 0.001 + 10.0 * 0.002 + 50.0 * 0.0001 + 5.0 * 0.00125;
    let uncached = 155.0 * 0.001 + 10.0 * 0.002;

    let ok = by_turn(1);
    assert_eq!(ok.len(), 1);
    let ok = ok[0];
    assert_eq!((ok.agent_type.as_deref(), ok.outcome.as_str(), ok.error_kind.as_deref()), (Some("orchestrator"), "ok", None));
    assert_eq!((ok.retries, ok.fallback), (0, false));
    assert!(ok.ttft_ms.is_some() && ok.latency_ms.is_some());
    assert_eq!((ok.input, ok.output, ok.cache_read, ok.cache_write, ok.reasoning), (100, 10, 50, 5, 2));
    assert!(near(ok.cost_usd, cost), "{:?}", ok.cost_usd);
    assert!(near(ok.cost_uncached_usd, uncached), "{:?}", ok.cost_uncached_usd);

    let retried = by_turn(2);
    assert_eq!(retried.len(), 1, "the 429 itself is not a call");
    assert_eq!((retried[0].outcome.as_str(), retried[0].retries, retried[0].fallback), ("ok", 1, false));

    let fell = by_turn(3);
    assert_eq!((fell[0].outcome.as_str(), fell[0].retries, fell[0].fallback), ("ok", 0, true));

    let failed = by_turn(4);
    assert_eq!(failed.len(), 1);
    let failed = failed[0];
    assert_eq!((failed.agent_type.as_deref(), failed.outcome.as_str(), failed.error_kind.as_deref()), (Some("orchestrator"), "failed", Some("server")));
    assert_eq!((failed.input, failed.output, failed.cache_read, failed.cache_write, failed.reasoning), (0, 0, 0, 0, 0));
    assert_eq!((failed.cost_usd, failed.cost_uncached_usd, failed.ttft_ms), (None, None, None));
    assert!(failed.latency_ms.is_some());

    let cancelled = by_turn(5);
    assert_eq!(cancelled.len(), 1);
    let cancelled = cancelled[0];
    assert_eq!((cancelled.agent_type.as_deref(), cancelled.outcome.as_str(), cancelled.error_kind.as_deref()), (Some("orchestrator"), "cancelled", None));
    assert_eq!((cancelled.input, cancelled.output), (0, 0), "the stream carried no usage: zero tokens");
    assert!(cancelled.ttft_ms.is_some());
}

#[tokio::test]
async fn a_cancel_before_any_output_still_leaves_a_cancelled_row() {
    let env = Env::new();
    let script = ScriptedProvider::steps(vec![Step::Hang(vec![])]);
    let models = Rec::new(script.clone());
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), teff_core::session::Approvals::Interactive, move |b| {
        b.models(models);
    });
    let (session, _) = started(&mut front).await;
    prompt(&mut front, "cancel early").await;
    for _ in 0..200 {
        if !script.requests().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!script.requests().is_empty(), "the request was sent before the cancel");
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    let rows = usage_rows(&env, &session);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!((rows[0].outcome.as_str(), rows[0].output), ("cancelled", 0));
}

#[tokio::test]
async fn a_failure_after_retries_counts_them() {
    let env = Env::new();
    let script = ScriptedProvider::steps(vec![
        Step::Fail(ProviderError::RateLimited { reset: None }),
        Step::Fail(ProviderError::RateLimited { reset: None }),
        Step::Fail(ProviderError::Auth),
    ]);
    let models = Rec::new(script);
    let shared = models.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), teff_core::session::Approvals::Interactive, move |b| {
        b.models(shared);
    });
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let rows = usage_rows(&env, &session);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].outcome.as_str(), rows[0].error_kind.as_deref(), rows[0].retries), ("failed", Some("auth"), 2));
}

#[tokio::test]
async fn the_utility_recorder_writes_agent_type_utility() {
    let env = Env::new();
    let models = Rec::new(ScriptedProvider::new(vec![text_reply("hello")]));
    let db = env.db();
    let session = SessionId::from("s-util");
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at)
             VALUES ('s-util', 'orchestrator', 'manual', 'efficient', 1, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    models.fallback.store(true, Ordering::SeqCst);
    let rec = Recorder { db: &db, session: &session, turn: 1 };
    let text = utility::complete(models.as_ref(), Role::Worker, "system", "prompt", 100, Some(rec)).await.unwrap();
    assert_eq!(text, "hello");
    db.flush().unwrap();
    let rows = db.read(|c| rows::usage(c, "s-util")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].agent_type.as_deref(), Some("utility"), "whatever role's model answered");
    assert_eq!((rows[0].outcome.as_str(), rows[0].retries, rows[0].fallback), ("ok", 0, true));
    assert!(near(rows[0].cost_uncached_usd, 155.0 * 0.001 + 10.0 * 0.002));
}

fn role_models(env: &Env, providers: &[(&str, ScriptedProvider)]) -> Arc<RoleModels> {
    let mut config = Config::default();
    for id in ["fa", "fb"] {
        config.providers.insert(
            id.into(),
            ProviderCfg {
                base_url: Some("http://127.0.0.1:1/v1".into()),
                format: Some(WireFormat::ChatCompletions),
                ..Default::default()
            },
        );
    }
    let workflow: Workflow =
        serde_json::from_value(json!({"version": 1, "roles": {"orchestrator": ["fa/one", "fb/two"]}})).unwrap();
    let settings = Arc::new(Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let map: HashMap<String, Arc<dyn Provider>> =
        providers.iter().map(|(m, p)| ((*m).to_string(), Arc::new(p.clone()) as Arc<dyn Provider>)).collect();
    Arc::new(RoleModels::from_parts(
        settings,
        registry,
        env.tmp.path().join("cache").join("exhausted.json"),
        Arc::new(move |_entry, model, _key| Ok(map[&model.id].clone())),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(std::time::SystemTime::now),
    ))
}

fn key(provider: &str, model: &str) -> ModelKey {
    ModelKey { provider: provider.into(), model: model.into() }
}

#[tokio::test]
async fn role_models_call_every_entry_but_the_first_a_fallback_unless_overridden() {
    let env = Env::new();
    let models = role_models(&env, &[]);
    assert!(!models.is_fallback(Role::Orchestrator, &key("fa", "one")));
    assert!(models.is_fallback(Role::Orchestrator, &key("fb", "two")));
    // a role with no list has no first model to fall back from
    assert!(!models.is_fallback(Role::Reviewer, &key("fb", "two")));
    // the user picked it: not a fallback
    models.set_override(Role::Orchestrator, Some(key("fb", "two"))).unwrap();
    assert!(!models.is_fallback(Role::Orchestrator, &key("fb", "two")));
    models.set_override(Role::Orchestrator, None).unwrap();
    assert!(models.is_fallback(Role::Orchestrator, &key("fb", "two")));
}

#[tokio::test]
async fn a_call_answered_after_a_rate_limit_moved_to_the_second_model_is_a_fallback_row() {
    let env = Env::new();
    let one = ScriptedProvider::steps(vec![Step::Fail(ProviderError::RateLimited {
        reset: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)),
    })]);
    let two = ScriptedProvider::new(vec![text_reply("from two")]);
    let models = role_models(&env, &[("one", one), ("two", two)]);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), teff_core::session::Approvals::Interactive, move |b| {
        b.models(models);
    });
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let rows = usage_rows(&env, &session);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].provider.as_str(), rows[0].fallback, rows[0].retries), ("fb", true, 1));
}
