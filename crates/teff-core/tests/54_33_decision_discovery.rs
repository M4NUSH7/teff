//! A provider that already has a key gets its latest decision model, probed before use.

#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use server::{Reply, Server};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::judge_discover::{Discovery, Found, KeyFrom, PickFn, State, discover};
use teff_core::judge_source::{self, CACHE_FILE, Deps, pin_from};
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::{self, ListFile};
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::TeffHome;

const OPENROUTER_LIST: &str = include_str!("../../teff-provider/tests/fixtures/decision_lists/openrouter.json");
const TYPED_OK: &str = include_str!("../../teff-provider/tests/fixtures/decisions/probe.json");
/// The Gemini probe is one yes-or-no question, answered by the recorded reply.
const GEMINI_OK: &str = include_str!("fixtures/decisions/google_ok.json");
const NOW: u64 = 1_000_000;

type Keys = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

fn keys(prefix: &'static str, ids: &'static [&'static str]) -> Keys {
    Arc::new(move |entry| ids.contains(&entry.id.as_str()).then(|| Secret::new(format!("{prefix}-{}", entry.id))))
}

fn typed_ok() -> Reply {
    Reply::status(200, TYPED_OK)
}

fn gemini_ok() -> Reply {
    let recorded: Value = serde_json::from_str(GEMINI_OK).unwrap();
    Reply::status(200, &recorded["body"].to_string())
}

fn refused() -> Reply {
    Reply::status(401, r#"{"error":{"message":"invalid key"}}"#)
}

/// A stand-in for the family rule: the highest `<family>-<digits.dots>` of the list.
fn test_pick() -> PickFn {
    Arc::new(|family: Family, entries: &[ListEntry]| {
        entries
            .iter()
            .filter_map(|entry| {
                let tail = entry.id.rsplit('/').next()?.strip_prefix(family.as_str())?.strip_prefix('-')?;
                let parts: Option<Vec<u32>> = tail.split('.').map(|p| p.parse().ok()).collect();
                Some((parts?, tail.to_owned(), entry.id.clone()))
            })
            .max()
            .map(|(_, version, id)| Picked { id, family, version, alias: false })
    })
}

fn recorded_ids() -> Vec<String> {
    let value: Value = serde_json::from_str(OPENROUTER_LIST).unwrap();
    value["data"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect()
}

struct World {
    _tmp: tempfile::TempDir,
    servers: Vec<(&'static str, Server)>,
    deps: Deps,
    settings: Settings,
}

impl World {
    async fn new(providers: Vec<(&'static str, Vec<Reply>)>, with_key: &'static [&'static str]) -> World {
        let tmp = tempfile::tempdir().unwrap();
        let mut servers = Vec::new();
        let mut entries = Vec::new();
        for (id, replies) in providers {
            let server = Server::start(replies).await;
            let format = if id == "google" { "gemini" } else { "chat_completions" };
            entries.push(json!({
                "id": id, "name": id, "base_url": server.base, "key_env": [format!("TEST_{id}")],
                "format": format, "local": false, "models": []
            }));
            servers.push((id, server));
        }
        let catalogue: Catalogue = serde_json::from_value(json!({"source": "fixture", "providers": entries})).unwrap();
        let deps = Deps {
            catalogue,
            caps: CapabilityFile::default(),
            data: DecisionsData::default(),
            cache_dir: tmp.path().join("cache"),
            key: keys("secret", with_key),
            row_key: Arc::new(|_| None),
            pick: test_pick(),
            now: Arc::new(|| NOW),
        };
        let settings = Settings {
            config: Config::default(),
            workflow: Workflow::default(),
            instructions: Instructions::default(),
            trust: TrustState::NotNeeded,
            warnings: vec![],
        };
        World { _tmp: tmp, servers, deps, settings }
    }

    fn list(&self, provider: &str, models: &[&str]) {
        let file = ListFile { fetched_at: NOW, models: models.iter().map(|m| (*m).to_owned()).collect() };
        model_list::write(&self.deps.cache_dir, provider, &file).unwrap();
    }

    async fn discover(&self) -> Discovery {
        let pin = pin_from(&self.settings);
        discover(&self.deps.inputs(&self.settings, pin, false)).await
    }

    fn requests(&self, provider: &str) -> Vec<server::Recorded> {
        self.servers.iter().find(|(id, _)| *id == provider).unwrap().1.requests()
    }
}

fn found<'a>(d: &'a Discovery, provider: &str, family: Family) -> &'a Found {
    d.found
        .iter()
        .find(|f| f.provider == provider && f.family == Some(family))
        .unwrap_or_else(|| panic!("no entry for {provider} {}: {:?}", family.as_str(), d.found))
}

fn serving(d: &Discovery, family: Family) -> Option<&str> {
    d.serving.get(&family).map(String::as_str)
}

#[tokio::test]
async fn a_set_up_provider_gets_its_model() {
    let world = World::new(vec![("openrouter", vec![typed_ok()])], &["openrouter"]).await;
    let ids = recorded_ids();
    world.list("openrouter", &ids.iter().map(String::as_str).collect::<Vec<_>>());
    let d = world.discover().await;
    for (family, id) in [(Family::Jev, "typesafe/jev-1.16"), (Family::GeminiDecision, "google/gemini-decision-2")] {
        let entry = found(&d, "openrouter", family);
        assert_eq!(entry.picked.as_ref().map(|p| p.id.as_str()), Some(id));
        assert_eq!((&entry.state, entry.key_from), (&State::Ok, Some(KeyFrom::Provider)));
        assert_eq!(serving(&d, family), Some("openrouter"));
    }
}

#[tokio::test]
async fn no_key_no_discovery() {
    let mut world = World::new(vec![("openrouter", vec![typed_ok()])], &[]).await;
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    world.deps.pick = Arc::new(move |_, _: &[ListEntry]| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    });
    let d = world.discover().await;
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no list is read without a key");
    assert!(world.requests("openrouter").is_empty());
    assert!(d.serving.is_empty());
    let states: Vec<&State> = d.found.iter().filter(|f| f.provider == "openrouter").map(|f| &f.state).collect();
    assert!(!states.is_empty() && states.iter().all(|s| **s == State::NoKey), "{states:?}");
}

#[tokio::test]
async fn the_direct_provider_comes_first() {
    let world = World::new(
        vec![("google", vec![gemini_ok()]), ("typesafe", vec![typed_ok()]), ("openrouter", vec![typed_ok()])],
        &["google", "typesafe", "openrouter"],
    )
    .await;
    world.list("google", &["gemini-decision-2"]);
    world.list("typesafe", &["jev-1.16"]);
    world.list("openrouter", &["typesafe/jev-1.16", "google/gemini-decision-2"]);
    let d = world.discover().await;
    assert_eq!(serving(&d, Family::Jev), Some("typesafe"));
    assert_eq!(serving(&d, Family::GeminiDecision), Some("google"));
}

#[tokio::test]
async fn a_named_provider_is_the_only_one() {
    let mut world = World::new(
        vec![("typesafe", vec![typed_ok()]), ("openrouter", vec![refused()])],
        &["typesafe", "openrouter"],
    )
    .await;
    world.settings.config.judge.provider = "openrouter".into();
    world.list("typesafe", &["jev-1.16"]);
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let d = world.discover().await;
    assert!(world.requests("typesafe").is_empty(), "no request goes to another provider");
    assert!(d.serving.is_empty(), "the fixed rules answer: {:?}", d.serving);
    assert!(matches!(found(&d, "openrouter", Family::Jev).state, State::Rejected(_)));
}

#[tokio::test]
async fn a_found_model_is_probed_before_use() {
    let world = World::new(
        vec![("vercel", vec![refused()]), ("openrouter", vec![typed_ok()])],
        &["vercel", "openrouter"],
    )
    .await;
    world.list("vercel", &["typesafe-ai/jev-1.16"]);
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let d = world.discover().await;
    assert!(!world.requests("vercel").is_empty(), "the first provider was probed");
    assert!(matches!(found(&d, "vercel", Family::Jev).state, State::Rejected(_)));
    assert_eq!(serving(&d, Family::Jev), Some("openrouter"));
    assert_eq!(world.requests("openrouter")[0].json()["model"], "typesafe/jev-1.16");
}

#[tokio::test]
async fn the_rows_own_key_comes_first() {
    let mut world = World::new(vec![("openrouter", vec![typed_ok()])], &["openrouter"]).await;
    world.deps.row_key = keys("row", &["openrouter"]);
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let d = world.discover().await;
    assert_eq!(found(&d, "openrouter", Family::Jev).key_from, Some(KeyFrom::Row));
    let sent = world.requests("openrouter");
    assert_eq!(sent[0].header("authorization"), Some("Bearer row-openrouter"));
}

#[tokio::test]
async fn a_later_version_is_taken_after_its_probe() {
    let world = World::new(vec![("openrouter", vec![typed_ok()])], &["openrouter"]).await;
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let first = world.discover().await;
    assert_eq!(serving(&first, Family::Jev), Some("openrouter"));
    let probes = world.requests("openrouter").len();
    world.list("openrouter", &["typesafe/jev-1.16", "typesafe/jev-1.17"]);
    let next = world.discover().await;
    let picked = found(&next, "openrouter", Family::Jev).picked.clone().expect("a model");
    assert_eq!(picked.id, "typesafe/jev-1.17");
    assert!(world.requests("openrouter").len() > probes, "the new model is probed");
    assert_eq!(next.changes, ["decision model: jev-1.16 -> jev-1.17 (openrouter)"]);
}

#[tokio::test]
async fn the_old_key_and_the_old_cache_are_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let home = TeffHome::at(tmp.path().join("home"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    std::fs::write(home.config_toml(), "[judge]\njev_gateway = \"openrouter\"\n").unwrap();
    let project = teff_store::project::discover(&root).unwrap();
    let loaded = judge_source::load_settings(&home, &project, &root).expect("settings load");
    assert!(loaded.warnings.iter().any(|w| w.starts_with("unknown key judge.jev_gateway")), "{:?}", loaded.warnings);

    let world = World::new(vec![("openrouter", vec![typed_ok()])], &["openrouter"]).await;
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let old = json!({"provider": "vercel", "model": "typesafe-ai/jev", "path": null, "ok": true,
        "probed_at": NOW, "key_tag": "00000000", "pinned": false});
    std::fs::create_dir_all(&world.deps.cache_dir).unwrap();
    std::fs::write(world.deps.cache_dir.join(CACHE_FILE), old.to_string()).unwrap();
    let d = world.discover().await;
    assert_eq!(serving(&d, Family::Jev), Some("openrouter"));
    let stored = std::fs::read_to_string(world.deps.cache_dir.join(CACHE_FILE)).unwrap();
    assert!(stored.contains("typesafe/jev-1.16") && !stored.contains("typesafe-ai/jev"), "{stored}");
}

#[tokio::test]
async fn discovery_sends_no_card() {
    let world = World::new(vec![("openrouter", vec![typed_ok()])], &["openrouter"]).await;
    world.list("openrouter", &["typesafe/jev-1.16", "google/gemini-decision-2"]);
    world.discover().await;
    let sent = world.requests("openrouter");
    assert!((1..=2).contains(&sent.len()), "one probe per model: {}", sent.len());
    for request in sent {
        assert_eq!((request.method.as_str(), request.path.as_str()), ("POST", "/api/alpha/decisions"));
    }
}
