//! 54-56: the judge source starts nothing it should not, and messages about removed things say what to do.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use config_common::Env;
use serde_json::json;
use teff_core::config::Settings;
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::judge_discover::PickFn;
use teff_core::judge_source::{self, Deps, SourceState, eligible};
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Decoded};
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::ListFile;
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::Db;

const MOCK: &str = "[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\n";

/// The highest `<family>[-<digits.dots>]` or `-latest` id of the list.
fn fake_pick() -> PickFn {
    Arc::new(|family: Family, entries: &[ListEntry]| -> Option<Picked> {
        entries
            .iter()
            .filter_map(|e| {
                let tail = e.id.rsplit('/').next()?.to_ascii_lowercase();
                let tail = tail.strip_prefix(family.as_str())?;
                let version = match tail {
                    "" | "-latest" => "",
                    t => t.strip_prefix('-').filter(|v| v.split('.').all(|p| p.parse::<u32>().is_ok()))?,
                };
                Some(Picked { id: e.id.clone(), family, version: version.to_string(), alias: tail == "-latest" })
            })
            .max_by_key(|p| p.version.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>())
    })
}

/// The cached model list of each provider the picks read.
fn write_lists(cache_dir: &Path) {
    let file = ListFile { fetched_at: 1, models: vec!["gemini-decision-1".to_string()] };
    teff_provider::model_list::write(cache_dir, "google", &file).unwrap();
}

/// A Google key and nothing else; the server address is never reached by these tests.
fn deps(cache_dir: PathBuf, key: bool) -> Deps {
    let catalogue: Catalogue = serde_json::from_value(json!({"source": "fixture", "providers": [{
        "id": "google", "name": "google", "base_url": "http://127.0.0.1:9/v1", "key_env": ["GOOGLE_KEY"],
        "format": "gemini", "local": false, "models": []
    }]}))
    .unwrap();
    write_lists(&cache_dir);
    Deps {
        catalogue,
        caps: CapabilityFile::default(),
        data: DecisionsData::default(),
        cache_dir,
        key: Arc::new(move |entry: &ProviderEntry| (key && entry.id == "google").then(|| Secret::new("secret".to_string()))),
        row_key: Arc::new(|_| None),
        pick: fake_pick(),
        now: Arc::new(|| 1_000_000),
    }
}

/// The settings the loader reads from a user file whose `[judge]` table is `judge`.
fn settings(env: &Env, judge: &str) -> Settings {
    env.write_home("config.toml", &format!("[judge]\n{judge}\n"));
    env.load().0
}

fn session(env: &Env) -> (Arc<Asker>, Arc<DecisionSink>) {
    let db = Arc::new(Db::open(&env.home.root().join("decisions.db")).unwrap());
    let sink = Arc::new(DecisionSink::new(db));
    let ask = Arc::new(Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .map(|_| Answer { probabilities: vec![0.9], decoded: Decoded::Noul(true), checkpoint: "judge-model".into(), cached: false })
            .collect()
    })));
    (ask, sink)
}

/// The source wiring of one session, as `judge_source::install` builds it.
fn installed(env: &Env, judge: &str, key: bool) -> Arc<SourceState> {
    env.write_home("config.toml", &format!("[judge]\n{judge}\n{MOCK}"));
    let prepared = teff_core::session::prepare_in(env.home.clone(), env.root()).unwrap();
    let (ask, sink) = session(env);
    let mut builder = EngineBuilder::new();
    let cache = env.home.cache();
    judge_source::install_with(&mut builder, &prepared, &ask, &sink, Arc::new(move || deps(cache.clone(), key)));
    builder.get::<SourceState>().unwrap()
}

#[tokio::test]
async fn mode_off_leaves_no_lane_eligible() {
    let env = Env::new();
    assert!(!eligible(&settings(&env, "mode = \"off\"")));
    let state = installed(&env, "mode = \"off\"", true);
    assert!(!state.started() && state.router().is_none());
}

#[tokio::test]
async fn no_key_starts_no_resolution() {
    let env = Env::new();
    let state = installed(&env, "mode = \"auto\"", false);
    assert!(!state.started() && state.router().is_none());
}

#[test]
fn a_version_1_workflow_note_says_to_write_workflow_toml() {
    let env = Env::new();
    env.write_project(".teff/workflow.json", r#"{"version":1}"#);
    let (_, sources) = env.load();
    let notes = sources.notes();
    assert!(notes.iter().any(|n| n.contains("write its settings into workflow.toml")), "{notes:?}");
}

#[test]
fn an_agent_table_warns_once_and_says_agents_are_files() {
    let env = Env::new();
    env.global_toml("version = 2\n\n[agents.reviewer]\nmodel = \"a/b\"\n");
    let (settings, _) = env.load();
    let lines: Vec<&String> = settings.warnings.iter().filter(|w| w.contains("agents.reviewer")).collect();
    assert_eq!(lines.len(), 1, "{:?}", settings.warnings);
    assert!(lines[0].contains("agents are files"), "{}", lines[0]);
}
