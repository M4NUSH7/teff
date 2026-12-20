//! A model list that is not fetched yet does not leave the decision source on cooldown.

#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::sync::Arc;

use serde_json::json;
use server::{Reply, Server};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::judge_discover::PickFn;
use teff_core::judge_source::{self, Deps, Resolution, Why, pin_from};
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::{self, ListFile};
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};

const TYPED_OK: &str = include_str!("../../teff-provider/tests/fixtures/decisions/probe.json");
const NOW: u64 = 1_000_000;

type Keys = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

fn keys(prefix: &'static str, ids: &'static [&'static str]) -> Keys {
    Arc::new(move |entry| ids.contains(&entry.id.as_str()).then(|| Secret::new(format!("{prefix}-{}", entry.id))))
}

fn typed_ok() -> Reply {
    Reply::status(200, TYPED_OK)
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
            entries.push(json!({
                "id": id, "name": id, "base_url": server.base, "key_env": [format!("TEST_{id}")],
                "format": "chat_completions", "local": false, "models": []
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

    /// One question's resolution of the source, with the cache the earlier ones left.
    async fn resolve(&self) -> Resolution {
        let pin = pin_from(&self.settings);
        let resolution = judge_source::resolve(&self.deps.inputs(&self.settings, pin, false)).await;
        assert_eq!(resolution.why, Why::Auto);
        resolution
    }

    fn requests(&self, provider: &str) -> Vec<server::Recorded> {
        self.servers.iter().find(|(id, _)| *id == provider).unwrap().1.requests()
    }
}

#[tokio::test]
async fn a_list_that_is_not_fetched_yet_leaves_no_failure() {
    let world = World::new(vec![("typesafe", vec![typed_ok()])], &["typesafe"]).await;
    let first = world.resolve().await;
    assert!(first.chosen.is_none(), "there is no list yet: {first:?}");
    assert!(world.requests("typesafe").is_empty(), "there is no model to probe");
    assert_eq!(judge_source::read_cache(&world.deps.cache_dir), None, "the failure is not cached");

    world.list("typesafe", &["jev-1.16"]);
    let next = world.resolve().await;
    let chosen = next.chosen.as_ref().map(|c| (c.provider.as_str(), c.model.as_str()));
    assert_eq!(chosen, Some(("typesafe", "jev-1.16")), "{next:?}");
}

#[tokio::test]
async fn a_rejected_key_still_caches_its_failure() {
    let world = World::new(vec![("typesafe", vec![]), ("openrouter", vec![refused()])], &["typesafe", "openrouter"]).await;
    let first = world.resolve().await;
    assert!(first.chosen.is_none(), "there is no list yet: {first:?}");
    assert_eq!(judge_source::read_cache(&world.deps.cache_dir), None, "the failure is not cached");

    // one source still has no list, the other one refuses the key: not only a missing list
    world.list("openrouter", &["typesafe/jev-1.16"]);
    let rejected = world.resolve().await;
    assert!(rejected.chosen.is_none(), "{rejected:?}");
    let probes = world.requests("openrouter").len();
    assert!(probes > 0, "the key was tried");
    let stored = judge_source::read_cache(&world.deps.cache_dir).expect("the failure is cached");
    assert!(!stored.ok, "{stored:?}");

    let again = world.resolve().await;
    assert!(again.cached && again.chosen.is_none(), "{again:?}");
    assert_eq!(world.requests("openrouter").len(), probes, "no new request within the cooldown");
}
