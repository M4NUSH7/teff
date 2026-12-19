//! Provider errors in the loop: fallback, pause and resume, usage and what gets stored.

use crate::loop_common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use loop_common::*;
use serde_json::json;
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, Workflow, WireFormat};
use teff_core::facts::{FactKind, Facts};
use teff_core::models::{Models, PickError, RoleModels};
use teff_core::protocol::{Event, Role};
use teff_core::providers::registry;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step, engine_pair, engine_with, text_reply, tool_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{Provider, ProviderError, Secret, Usage};

fn settings(roles: serde_json::Value) -> Settings {
    let mut config = Config::default();
    for id in ["fa", "fb"] {
        config.providers.insert(
            id.into(),
            ProviderCfg {
                base_url: Some("http://127.0.0.1:1/v1".into()),
                format: Some(WireFormat::ChatCompletions),
                // A reset the error does not name runs one second from the failing call.
                window: Some("1s".into()),
                ..Default::default()
            },
        );
    }
    let workflow: Workflow = serde_json::from_value(json!({"version": 1, "roles": roles})).unwrap();
    Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn role_models(
    env: &Env,
    roles: serde_json::Value,
    providers: &[(&str, ScriptedProvider)],
) -> Arc<RoleModels> {
    let settings = Arc::new(settings(roles));
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let map: HashMap<String, Arc<dyn Provider>> = providers
        .iter()
        .map(|(model, p)| ((*model).to_string(), Arc::new(p.clone()) as Arc<dyn Provider>))
        .collect();
    Arc::new(RoleModels::from_parts(
        settings,
        registry,
        env.tmp.path().join("cache").join("exhausted.json"),
        Arc::new(move |_entry, model, _key| Ok(map[&model.id].clone())),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    ))
}

#[tokio::test]
async fn loop_rate_limit_moves_to_the_second_model() {
    let env = Env::new();
    let one = ScriptedProvider::steps(vec![Step::Fail(ProviderError::RateLimited {
        reset: Some(SystemTime::now() + Duration::from_secs(3600)),
    })]);
    let two = ScriptedProvider::new(vec![text_reply("from two"), text_reply("again two")]);
    let models = role_models(
        &env,
        json!({"orchestrator": ["fa/one", "fb/two"]}),
        &[("one", one.clone()), ("two", two.clone())],
    );
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(!events.iter().any(|e| matches!(e, Event::Paused { .. })));
    assert!(events.iter().any(|e| matches!(e, Event::Text { text, .. } if text == "from two")));
    run_turn(&mut front, "next").await;
    finish(front, handle).await;
    assert_eq!(one.requests().len(), 1, "the exhausted provider is not tried again");
    assert_eq!(two.requests().len(), 2);
    let state = std::fs::read_to_string(env.tmp.path().join("cache").join("exhausted.json")).unwrap();
    assert!(state.contains("\"fa\""), "{state}");
}

#[tokio::test(start_paused = true)]
async fn loop_exhausted_models_pause_then_resume() {
    let env = Env::new();
    let one = ScriptedProvider::steps(vec![
        // No reset: the pause is the provider's window from the failing call, whatever the
        // session took to start.
        Step::Fail(ProviderError::QuotaExhausted { reset: None }),
        Step::Respond(text_reply("back")),
    ]);
    let models = role_models(&env, json!({"orchestrator": ["fa/one"]}), &[("one", one.clone())]);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let mut events = Vec::new();
    loop {
        let event = front.events.recv().await.expect("the event channel closed");
        let done = matches!(event, Event::TurnEnded { .. });
        events.push(event);
        if done {
            break;
        }
    }
    finish(front, handle).await;
    let paused = events
        .iter()
        .position(|e| matches!(e, Event::Paused { until: Some(u), .. } if chrono::DateTime::parse_from_rfc3339(u).is_ok()))
        .expect("Paused with an RFC 3339 time");
    let resumed = events.iter().position(|e| matches!(e, Event::Resumed)).expect("Resumed");
    let text = events
        .iter()
        .position(|e| matches!(e, Event::Text { text, .. } if text == "back"))
        .expect("the retried request answered");
    assert!(paused < resumed && resumed < text);
    assert_eq!(one.requests().len(), 2);
}

#[tokio::test]
async fn loop_a_role_without_a_model_ends_the_turn_with_the_hint() {
    let env = Env::new();
    let models = role_models(&env, json!({}), &[]);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(events
        .iter()
        .any(|e| matches!(e, Event::Error { message } if message.to_lowercase().contains("no model is set for the orchestrator"))));
}

#[tokio::test]
async fn loop_other_provider_errors_end_the_turn_and_are_stored() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "").unwrap();
    let script = ScriptedProvider::steps(vec![Step::Fail(ProviderError::Auth)]);
    let (mut front, handle) = engine_pair(&env.root, script);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(events.iter().any(|e| matches!(e, Event::Error { message } if message.contains("refused the key"))));
    let errors = env.db().read(|c| teff_store::rows::errors(c, 10)).unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].kind, "provider");
}

#[tokio::test]
async fn loop_usage_events_and_store_rows() {
    let env = Env::new();
    let mut first = tool_reply("", &[("c1", "echo", json!({"text": "hi"}))]);
    first.insert(
        first.len() - 1,
        teff_provider::StreamEvent::Usage(Usage {
            input: 100,
            output: 10,
            cache_read: 50,
            cache_write: 5,
            reasoning: 2,
            cost_usd: Some(0.25),
            response_id: None,
            cache_write_known: true,
        }),
    );
    // The later Usage event wins; put the priced one last.
    first.remove(first.len() - 3);
    let script = ScriptedProvider::new(vec![first, text_reply("done")]);
    let (mut front, handle) = engine_pair(&env.root, script);
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    let usage: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Usage { input, output, cache_read, cache_write, reasoning, cost_usd, context_used, model } => {
                Some((*input, *output, *cache_read, *cache_write, *reasoning, *cost_usd, *context_used, model.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(usage.len(), 2, "one per model call");
    let (i, o, cr, cw, r, cost, ctx, model) = &usage[0];
    assert_eq!((*i, *o, *cr, *cw, *r), (100, 10, 50, 5, 2));
    assert!((cost - 0.25).abs() < 1e-9);
    assert!((ctx - 0.00155).abs() < 1e-6, "{ctx}");
    assert_eq!(model, "scripted-1");
    assert_eq!(usage[1].5, 0.0, "no price and no reported cost is zero");

    let db = env.db();
    let rows = db.read(|c| teff_store::rows::usage(c, &session.0)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].input, rows[0].cache_read, rows[0].cache_write, rows[0].reasoning), (100, 50, 5, 2));
    assert_eq!(rows[0].cost_usd, Some(0.25));
    assert_eq!(rows[0].provider, "scripted");
    assert_eq!(rows[0].model_served.as_deref(), Some("scripted-1"));

    let messages = read_session(&db, &session);
    let roles: Vec<_> = messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
    assert!(messages[2].blocks.as_deref().unwrap().contains("\"t\":\"result\""));

    let calls = db.read(|c| teff_store::rows::tool_calls(c, &session.0)).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!((calls[0].tool.as_str(), calls[0].status.as_str()), ("echo", "ok"));
    assert_eq!(calls[0].approval.as_deref(), Some("mode"));
    assert_eq!(calls[0].message_id.as_deref(), Some(messages[1].id.as_str()));

    let facts = Facts::new(Arc::new(db)).for_session(&session).unwrap();
    let kinds: Vec<_> = facts.iter().map(|f| f.fact.kind).collect();
    assert_eq!(kinds.iter().filter(|k| **k == FactKind::Model).count(), 2);
    assert_eq!(kinds.iter().filter(|k| **k == FactKind::Tool).count(), 1);
    assert_eq!(kinds.iter().filter(|k| **k == FactKind::Turn).count(), 1);
    let model_fact = facts.iter().find(|f| f.fact.kind == FactKind::Model).unwrap();
    assert_eq!(model_fact.fact.tokens_in, Some(155));
    assert_eq!(model_fact.fact.tokens_out, Some(10));
    let detail = model_fact.fact.detail.clone().unwrap();
    assert_eq!(detail["model_served"], "scripted-1");
    assert_eq!(detail["retries"], 0);
    let tool_fact = facts.iter().find(|f| f.fact.kind == FactKind::Tool).unwrap();
    assert_eq!(tool_fact.fact.tool.as_deref(), Some("echo"));
    assert_eq!(tool_fact.fact.call.as_ref().map(|c| c.0.as_str()), Some("c1"));
    let seqs: Vec<_> = facts.iter().map(|f| (f.turn, f.seq)).collect();
    let mut sorted = seqs.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(seqs, sorted, "(turn, seq) is unique and ordered");
}

fn catalogue_models(env: &Env, roles: serde_json::Value, keyed: &'static [&'static str]) -> RoleModels {
    let workflow: Workflow = serde_json::from_value(json!({"version": 1, "roles": roles})).unwrap();
    let settings = Arc::new(Settings {
        config: Config::default(),
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let dummy = ScriptedProvider::new(vec![]);
    RoleModels::from_parts(
        settings,
        registry,
        env.tmp.path().join("cache").join("exhausted.json"),
        Arc::new(move |_e, _m, _k| Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)),
        Arc::new(move |entry| keyed.contains(&entry.id.as_str()).then(|| Secret::new("k"))),
        Arc::new(SystemTime::now),
    )
}

#[test]
fn loop_pick_skips_unusable_fallback_and_picks_the_next() {
    let env = Env::new();
    let models = catalogue_models(&env, json!({"orchestrator": ["anthropic/x", "openrouter/y"]}), &["openrouter"]);
    let picked = models.pick(Role::Orchestrator).unwrap();
    assert_eq!(picked.key.provider, "openrouter");
    assert_eq!(picked.key.model, "y");

    let none = catalogue_models(&env, json!({"orchestrator": ["anthropic/x"]}), &["openrouter"]);
    match none.pick(Role::Orchestrator) {
        Err(PickError::NoModel { .. }) => {}
        Err(PickError::Exhausted { .. }) => panic!("expected NoModel after the list is used up, got Exhausted"),
        Ok(p) => panic!("expected NoModel after the list is used up, got {}", p.key),
    }
}

#[test]
fn loop_pick_avoiding_uses_the_other_list_entry() {
    let env = Env::new();
    let models = catalogue_models(
        &env,
        json!({"orchestrator": ["openrouter/a", "openrouter/b"]}),
        &["openrouter"],
    );
    let avoid = ModelKey {
        provider: "openrouter".into(),
        model: "a".into(),
    };
    let picked = models.pick_avoiding(Role::Orchestrator, &avoid).unwrap();
    assert_eq!(picked.key.model, "b");

    let only = catalogue_models(&env, json!({"orchestrator": ["openrouter/a"]}), &["openrouter"]);
    let picked = only.pick_avoiding(Role::Orchestrator, &avoid).unwrap();
    assert_eq!(picked.key.model, "a", "falls back to pick when the list has no other entry");
}

/// `teff provider check` writes `cache/capabilities.json`; a session's registry reads it.
#[test]
fn loop_probed_capabilities_reach_the_session_registry() {
    use teff_provider::probe::{CAPABILITIES_FILE, CapabilityFile, CapabilityRecord};

    let env = Env::new();
    let cache = env.tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let settings = Arc::new(settings(json!({"orchestrator": ["fa/probed-model"]})));
    let dummy = ScriptedProvider::new(vec![]);
    let build = || {
        let dummy = dummy.clone();
        RoleModels::with_cache(
            settings.clone(),
            &cache,
            Arc::new(move |_e, _m, _k| Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)),
            Arc::new(|_| Some(Secret::new("k"))),
            Arc::new(SystemTime::now),
        )
        .unwrap()
    };

    let before = build().pick(Role::Orchestrator).unwrap();
    assert!(before.entry.caps.tools, "an unprobed model is assumed to call tools");

    let mut file = CapabilityFile::default();
    file.insert(
        "fa",
        "probed-model",
        CapabilityRecord {
            checked_at: 1,
            streaming: true,
            tool_calls: false,
            decisions: None,
            parallel_tool_calls: None,
            usage_fields: Vec::new(),
            format: WireFormat::ChatCompletions,
            error: None,
        },
    );
    file.save(&cache.join(CAPABILITIES_FILE)).unwrap();

    let after = build().pick(Role::Orchestrator).unwrap();
    assert!(!after.entry.caps.tools, "the probed tool_calls = false reaches the session");
}
