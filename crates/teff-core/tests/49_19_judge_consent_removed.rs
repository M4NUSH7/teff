//! 49-19: decisions need no consent step; an old `[judge.consent]` table is refused and upgraded.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use config_common::Env;
use serde_json::json;
use teff_core::config::Settings;
use teff_core::config::renamed::rewrite;
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::judge_discover::PickFn;
use teff_core::judge_privacy::{self, JudgeRefresh};
use teff_core::judge_source::{self, Deps, SourceState, build_router, eligible};
use teff_core::judge_transport::Source;
use teff_gate::ask::Asker;
use teff_gate::judge::{Judge, JudgeMode};
use teff_gate::protocol::{Answer, Decoded};
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::ListFile;
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::Db;

const MOCK: &str = "[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\n";

const OLD_CONSENT: &str = "# machine settings\n[judge]\nmode = \"auto\"\n\n# who may receive cards\n[judge.consent]\ngoogle = true\n";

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
fn write_lists(cache_dir: &std::path::Path) {
    for (id, model) in [("google", "gemini-decision-1")] {
        let file = ListFile { fetched_at: 1, models: vec![model.to_string()] };
        teff_provider::model_list::write(cache_dir, id, &file).unwrap();
    }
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

#[test]
fn an_old_consent_table_is_refused_and_upgraded() {
    let env = Env::new();
    env.write_home("config.toml", OLD_CONSENT);
    let message = env.try_load().expect_err("the consent table was loaded").to_string();
    assert!(message.contains("no consent step"), "{message}");
    assert!(message.contains("teff config upgrade"), "{message}");

    let out = rewrite("", OLD_CONSENT).unwrap();
    assert!(!out.config.contains("consent]") && !out.config.contains("google"), "{}", out.config);
    assert!(out.config.contains("mode = \"auto\""), "{}", out.config);
    for comment in ["# machine settings", "# who may receive cards"] {
        assert!(out.config.contains(comment), "{comment} is lost: {}", out.config);
    }
    let dropped = out.dropped.iter().find(|d| d.key == "judge.consent.google").unwrap_or_else(|| panic!("not reported: {:?}", out.dropped));
    assert!(dropped.note.contains("no consent step"), "{dropped:?}");
    let again = rewrite("", &out.config).unwrap();
    assert!(again.dropped.is_empty() && again.config == out.config, "{again:?}");
}

#[tokio::test]
async fn a_configured_source_is_eligible_with_no_consent_anywhere() {
    let env = Env::new();
    let settings = settings(&env, "mode = \"auto\"");
    assert!(eligible(&settings));
    let (ask, sink) = session(&env);
    let router = build_router(&settings, &deps(env.home.cache(), true), None, tokio::runtime::Handle::current(), &ask, &sink)
        .expect("a google lane");
    let lanes: Vec<Source> = router.report().iter().map(|lane| lane.source).collect();
    assert_eq!(lanes, [Source::Google]);
    assert!(router.usable());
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

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_source_file_names_the_consent_keys() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("../teff/src"), &mut files);
    assert!(files.len() > 100, "the scan found only {} files", files.len());
    let mut hits = Vec::new();
    for file in files.iter().filter(|f| f.file_name().is_none_or(|n| n != "renamed.rs")) {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            if line.contains("judge.consent") || line.contains("consent_text") {
                hits.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(hits.is_empty(), "{} lines left:\n{}", hits.len(), hits.join("\n"));
}

#[tokio::test]
async fn invalid_redaction_pattern_still_turns_the_judge_off() {
    let env = Env::new();
    env.write_home("config.toml", &format!("[judge]\nmode='remote'\nredact=['(']\n{MOCK}"));
    // An explicit judge list keeps `judge_source::install` from starting a probe of its own.
    env.write_home("workflow.json", r#"{"roles":{"judge":["mock/judge-model"]}}"#);
    let prepared = teff_core::session::prepare_in(env.home.clone(), env.root()).unwrap();
    let (ask, sink) = session(&env);
    let mut builder = EngineBuilder::new();
    judge_privacy::install(&mut builder, &prepared, &ask, &sink);
    builder.get::<JudgeRefresh>().unwrap().refresh();
    assert_eq!(ask.judge_status().mode, JudgeMode::Off);
}
