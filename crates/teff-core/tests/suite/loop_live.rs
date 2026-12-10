//! Live settings (ADR 0006 A.10, A.9): role, effort and provider changes reach the next request;
//! `SessionStarted` names the model without connecting.

use crate::loop_common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::json;
use teff_core::config::{
    self, Config, Instructions, Provider as ProviderCfg, Settings, Target, TeffHome, TrustState,
    WireFormat, Workflow,
};
use teff_core::engine::{CommandCx, Commands};
use teff_core::models::{Models, RoleModels};
use teff_core::protocol::{Event, Op, Role};
use teff_core::providers::registry;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, Provider, Secret};

const PROVIDERS: &str = "[providers.fa]\nbase_url = \"http://127.0.0.1:1/v1\"\nformat = \"chat_completions\"\n[providers.fa.models.m]\n";

/// `/save <provider/model>`: writes `roles.default` to the global workflow, then reloads.
struct SaveDefault {
    home: PathBuf,
}

impl Commands for SaveDefault {
    fn run<'a>(&'a self, _name: &'a str, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let home = TeffHome::at(&self.home);
            config::set(&home, cx.project(), "workflow.roles.default", args, Target::Global).unwrap();
            let line = match cx.reload_settings() {
                Ok(warnings) => format!("reloaded ({} warnings)", warnings.len()),
                Err(e) => format!("reload failed: {e}"),
            };
            let _ = cx.events().send(Event::Error { message: line }).await;
        })
    }
}

fn key(s: &str) -> ModelKey {
    let (provider, model) = s.split_once('/').unwrap();
    ModelKey {
        provider: provider.into(),
        model: model.into(),
    }
}

#[tokio::test]
async fn loop_writing_a_default_model_applies_to_the_next_prompt_without_a_restart() {
    let env = Env::new();
    let home = env.home();
    TeffHome::at(&home).ensure().unwrap();
    std::fs::write(home.join("config.toml"), PROVIDERS).unwrap();
    let project = teff_store::project::discover(&env.root).unwrap();
    let library = teff_store::Library::open(&TeffHome::at(&home)).unwrap();
    let (settings, _) =
        config::load_with_sources(&TeffHome::at(&home), &project, &library, &env.root).unwrap();
    drop(library);

    let script = ScriptedProvider::new(vec![text_reply("hello")]);
    let connected = script.clone();
    let models = Arc::new(
        RoleModels::with_cache(
            Arc::new(settings),
            &home.join("cache"),
            Arc::new(move |_e, _m, _k| Ok(Arc::new(connected.clone()) as Arc<dyn Provider>)),
            Arc::new(|_| Some(Secret::new("k"))),
            Arc::new(SystemTime::now),
        )
        .unwrap(),
    );
    let save = Arc::new(SaveDefault { home: home.clone() });
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        b.commands(save);
    });
    let (_, started_event) = started(&mut front).await;
    assert!(matches!(started_event, Event::SessionStarted { model: None, effort: None, .. }));

    let first = run_turn(&mut front, "hi").await;
    let hint = "no model is set for the orchestrator role and no default model; set one with /model default";
    assert!(
        first.iter().any(|e| matches!(e, Event::Error { message } if message == hint)),
        "{first:?}"
    );
    assert!(script.requests().is_empty());

    front
        .ops
        .send(Op::SlashCommand {
            name: "save".into(),
            args: "fa/m".into(),
        })
        .await
        .unwrap();
    let reloaded = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
    assert!(
        matches!(reloaded.last(), Some(Event::Error { message }) if message == "reloaded (0 warnings)"),
        "{reloaded:?}"
    );

    let second = run_turn(&mut front, "hi again").await;
    finish(front, handle).await;
    assert!(!second.iter().any(|e| matches!(e, Event::Error { .. })), "{second:?}");
    let text: String = second
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "hello");
    assert_eq!(script.requests().len(), 1);
    assert_eq!(script.requests()[0].model, "m");
}

fn settings(providers: &[(&str, &str)], roles: serde_json::Value) -> Settings {
    let mut config = Config::default();
    for (id, base) in providers {
        let mut p = ProviderCfg {
            base_url: Some((*base).into()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        };
        for m in ["m", "n", "x:free"] {
            p.models.insert(m.into(), Default::default());
        }
        config.providers.insert((*id).into(), p);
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

/// `RoleModels` whose connector counts connections; only provider `fa` has a key.
fn counted(env: &Env, s: Settings) -> (RoleModels, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let reg = registry(&s.config, teff_provider::catalogue::embedded()).unwrap();
    let dummy = ScriptedProvider::new(vec![]);
    let models = RoleModels::from_parts(
        Arc::new(s),
        reg,
        env.tmp.path().join("cache").join("exhausted.json"),
        Arc::new(move |_e, _m, _k| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)
        }),
        Arc::new(|e| (e.id == "fa" || e.id == "fb").then(|| Secret::new("k"))),
        Arc::new(SystemTime::now),
    );
    (models, count)
}

#[test]
fn loop_reload_drops_fallbacks_and_changed_providers_and_keeps_overrides() {
    let env = Env::new();
    let a = settings(
        &[("fa", "http://127.0.0.1:1/v1"), ("fb", "http://127.0.0.1:2/v1")],
        json!({"orchestrator": ["fa/m"], "implementor": ["fa/m"], "worker": ["fb/n"]}),
    );
    let (models, connects) = counted(&env, a);
    models.pick(Role::Implementor).unwrap();
    models.pick(Role::Worker).unwrap();
    assert_eq!(connects.load(Ordering::SeqCst), 2);
    assert_eq!(models.current(Role::Orchestrator), Some(key("fa/m")));
    models.set_override(Role::Reviewer, Some(key("fb/n"))).unwrap();
    models.set_effort(Role::Implementor, Some(Effort::Low)).unwrap();
    assert_eq!(models.effort(Role::Implementor), Some(Effort::Low));
    assert_eq!(models.effort(Role::Worker), Some(Effort::Low), "settings: worker = low");
    assert_eq!(models.effort(Role::Orchestrator), Some(Effort::High));

    // fa's entry changes (new base URL); the orchestrator list changes.
    let b = settings(
        &[("fa", "http://127.0.0.1:3/v1"), ("fb", "http://127.0.0.1:2/v1")],
        json!({"orchestrator": ["fb/n"], "implementor": ["fa/m"], "worker": ["fb/n"]}),
    );
    models.reload(Arc::new(b));
    assert_eq!(models.current(Role::Orchestrator), Some(key("fb/n")), "fallbacks rebuilt");
    models.pick(Role::Worker).unwrap();
    assert_eq!(connects.load(Ordering::SeqCst), 3, "every connection is rebuilt after a reload");
    let picked = models.pick(Role::Implementor).unwrap();
    assert_eq!(connects.load(Ordering::SeqCst), 4, "fa reconnects with its new entry");
    assert_eq!(picked.effort, Some(Effort::Low), "the effort override stays");
    assert_eq!(models.current(Role::Reviewer), Some(key("fb/n")), "the model override stays");
    models.set_effort(Role::Implementor, None).unwrap();
    assert_eq!(models.effort(Role::Implementor), Some(Effort::Medium));

    // A role list emptied by the reload is NoModel on the next pick.
    models.reload(Arc::new(settings(&[("fa", "http://127.0.0.1:3/v1")], json!({}))));
    assert!(models.pick(Role::Worker).is_err());
}

#[test]
fn loop_reload_uses_a_key_changed_in_the_keychain() {
    use std::sync::Mutex;

    let env = Env::new();
    let s = settings(&[("fa", "https://fa.example/v1")], json!({"default": ["fa/m"]}));
    let reg = registry(&s.config, teff_provider::catalogue::embedded()).unwrap();
    let keychain = Arc::new(Mutex::new("old-key".to_string()));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (k, sn) = (keychain.clone(), seen.clone());
    let dummy = ScriptedProvider::new(vec![]);
    let models = RoleModels::from_parts(
        Arc::new(s.clone()),
        reg,
        env.tmp.path().join("cache").join("exhausted.json"),
        Arc::new(move |_e, _m, key| {
            sn.lock().unwrap().push(key.map(|k| k.expose().to_string()).unwrap_or_default());
            Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)
        }),
        Arc::new(move |_e| Some(Secret::new(k.lock().unwrap().clone()))),
        Arc::new(SystemTime::now),
    );
    models.pick(Role::Worker).unwrap();
    // `/provider` edit stores a new key; the settings files do not change.
    *keychain.lock().unwrap() = "new-key".into();
    models.reload(Arc::new(s));
    models.pick(Role::Worker).unwrap();
    assert_eq!(*seen.lock().unwrap(), ["old-key", "new-key"]);
}

#[test]
fn loop_choices_list_configured_providers_with_variant_tools_and_reasoning() {
    let env = Env::new();
    // fa: a section and a key; fc: a section, no key (dim). The catalogue's own providers have
    // no key in this test, so none of them is configured.
    let s = settings(&[("fa", "http://127.0.0.1:1/v1"), ("fc", "https://fc.example/v1")], json!({}));
    let (models, connects) = counted(&env, s);
    let choices = models.choices();
    let keys: Vec<String> = choices.iter().map(|c| c.key.to_string()).collect();
    assert_eq!(keys, ["fa/m", "fa/n", "fa/x:free", "fc/m", "fc/n", "fc/x:free"]);
    assert!(choices.iter().all(|c| c.has_key == (c.key.provider == "fa")));
    let free = &choices[2];
    assert_eq!(free.variant.as_deref(), Some("free"));
    assert_eq!(choices[0].variant, None);
    assert!(choices[0].tools, "an unprobed model is assumed to call tools");
    assert_eq!(connects.load(Ordering::SeqCst), 0, "listing connects nothing");

    // A catalogue provider with a key is configured, with the catalogue's flags.
    let s = settings(&[], json!({}));
    let reg = registry(&s.config, teff_provider::catalogue::embedded()).unwrap();
    let (provider, reasoning) = reg
        .providers()
        .find_map(|p| p.models.iter().find(|m| m.caps.reasoning).map(|m| (p.id.clone(), m.id.clone())))
        .expect("the catalogue has a reasoning model");
    let p = provider.clone();
    let models = RoleModels::from_parts(
        Arc::new(s),
        reg,
        env.tmp.path().join("cache2").join("exhausted.json"),
        Arc::new(|_e, _m, _k| unreachable!("choices never connects")),
        Arc::new(move |e| (e.id == p).then(|| Secret::new("k"))),
        Arc::new(SystemTime::now),
    );
    let choices = models.choices();
    assert!(choices.iter().all(|c| c.key.provider == provider && c.has_key));
    assert!(choices.iter().any(|c| c.key.model == reasoning && c.reasoning));
    let mut sorted = choices.clone();
    sorted.sort_by(|a, b| a.key.model.cmp(&b.key.model));
    assert_eq!(sorted, choices);
}

#[tokio::test]
async fn loop_session_started_names_the_model_and_its_effort_without_connecting() {
    let env = Env::new();
    let s = settings(&[], json!({}));
    let reg = registry(&s.config, teff_provider::catalogue::embedded()).unwrap();
    let (provider, model) = reg
        .providers()
        .find_map(|p| p.models.iter().find(|m| m.caps.reasoning).map(|m| (p.id.clone(), m.id.clone())))
        .expect("the catalogue has a reasoning model");
    let mut s = s;
    s.workflow.roles.default = vec![format!("{provider}/{model}").parse().unwrap()];
    let p = provider.clone();
    let models = Arc::new(RoleModels::from_parts(
        Arc::new(s),
        reg,
        env.tmp.path().join("cache").join("exhausted.json"),
        Arc::new(|_e, _m, _k| unreachable!("SessionStarted never connects")),
        Arc::new(move |e| (e.id == p).then(|| Secret::new("k"))),
        Arc::new(SystemTime::now),
    ));
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    let (_, ev) = started(&mut front).await;
    finish(front, handle).await;
    let Event::SessionStarted { model: got, effort, .. } = ev else { panic!("{ev:?}") };
    assert_eq!(got, Some(format!("{provider}/{model}")));
    assert_eq!(effort.as_deref(), Some("high"), "orchestrator effort from the workflow");

    // A model without reasoning shows no effort.
    let env = Env::new();
    let mut s = settings(&[("fa", "http://127.0.0.1:1/v1")], json!({"default": ["fa/m"]}));
    s.workflow.effort.orchestrator = "high".into();
    let (models, _) = counted(&env, s);
    let models = Arc::new(models);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    let (_, ev) = started(&mut front).await;
    finish(front, handle).await;
    assert!(
        matches!(&ev, Event::SessionStarted { model: Some(m), effort: None, .. } if m == "fa/m"),
        "{ev:?}"
    );
}
