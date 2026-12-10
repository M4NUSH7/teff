//! The background refresh of provider model lists: which providers are fetched, that the hook
//! returns at once, and when the models reload.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use teff_core::hooks::{HookEvent, HookKind};
use teff_core::modellist::{self, Fetch, KeyOf, Listing, Now, Refresher};
use teff_core::protocol::SessionId;
use teff_provider::catalogue::embedded;
use teff_provider::model_list::{self, ListFile};
use teff_provider::{ProviderEntry, ProviderError, ProviderSettings, Registry, Secret, WireFormat};
use tokio::sync::Semaphore;

const NOW: u64 = 1_000_000;
const HOUR: u64 = 3600;
const IDS: [&str; 5] = ["stale", "fresh", "keyless", "local", "gone"];

/// Custom providers `stale`, `fresh`, `keyless`, `local` (on localhost) and `gone`.
struct Fake {
    registry: Registry,
    reloads: AtomicUsize,
}

impl Listing for Fake {
    fn providers(&self) -> Vec<ProviderEntry> {
        IDS.iter().filter_map(|id| self.registry.provider(id).cloned()).collect()
    }
    fn reload(&self) {
        self.reloads.fetch_add(1, Ordering::SeqCst);
    }
}

fn custom(id: &str, base: &str) -> (String, ProviderSettings) {
    let settings = ProviderSettings {
        base_url: Some(base.into()),
        format: Some(WireFormat::ChatCompletions),
        ..Default::default()
    };
    (id.to_string(), settings)
}

fn fake() -> Arc<Fake> {
    let settings: BTreeMap<_, _> = [
        custom("stale", "https://stale.example/v1"),
        custom("fresh", "https://fresh.example/v1"),
        custom("keyless", "https://keyless.example/v1"),
        custom("local", "http://localhost:1/v1"),
        custom("gone", "https://gone.example/v1"),
    ]
    .into();
    Arc::new(Fake {
        registry: Registry::from_catalogue(embedded(), &settings).unwrap(),
        reloads: AtomicUsize::new(0),
    })
}

fn write(cache: &std::path::Path, id: &str, age: u64, models: &[&str]) {
    let file = ListFile { fetched_at: NOW - age, models: models.iter().map(|m| m.to_string()).collect() };
    model_list::write(cache, id, &file).unwrap();
}

/// A key for every provider but `keyless` and `local`.
fn keyed() -> KeyOf {
    Arc::new(|entry| (entry.id != "keyless" && entry.id != "local").then(|| Secret::new("k")))
}

fn clock() -> Now {
    Arc::new(|| NOW)
}

/// A fetch that records the provider ids it was asked for and answers from `answers`; a
/// provider not in `answers` fails.
fn fetch_of(answers: BTreeMap<&'static str, Vec<&'static str>>, calls: Arc<Mutex<Vec<String>>>) -> Fetch {
    Arc::new(move |entry, _key| {
        calls.lock().unwrap().push(entry.id.clone());
        let answer = answers.get(entry.id.as_str()).cloned();
        Box::pin(async move {
            answer
                .map(|ids| ids.into_iter().map(String::from).collect())
                .ok_or(ProviderError::Network { detail: "down".into() })
        })
    })
}

fn refresher(cache: &std::path::Path, listing: &Arc<Fake>, fetch: Fetch) -> Refresher {
    Refresher::with_parts(cache.to_path_buf(), listing.clone(), fetch, keyed(), clock())
}

#[tokio::test]
async fn only_providers_with_a_key_or_local_and_a_missing_or_stale_list_are_fetched() {
    let cache = tempfile::tempdir().unwrap();
    let listing = fake();
    write(cache.path(), "stale", 25 * HOUR, &["old"]);
    write(cache.path(), "fresh", HOUR, &["fresh-1"]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let answers = BTreeMap::from([
        ("stale", vec!["new-b", "new-a"]),
        ("fresh", vec!["should-not-happen"]),
        ("local", vec!["l1"]),
        ("gone", vec!["g1"]),
    ]);
    let r = refresher(cache.path(), &listing, fetch_of(answers, calls.clone()));

    let changed = r.run().await;
    let asked: BTreeSet<String> = calls.lock().unwrap().iter().cloned().collect();
    assert_eq!(asked, BTreeSet::from(["stale".into(), "local".into(), "gone".into()]));
    assert_eq!(calls.lock().unwrap().len(), 3, "each once");
    assert_eq!(changed, 3);
    let stale = model_list::cached(cache.path(), "stale").unwrap();
    assert_eq!((stale.models, stale.fetched_at), (vec!["new-a".to_string(), "new-b".to_string()], NOW));
    let fresh = model_list::cached(cache.path(), "fresh").unwrap();
    assert_eq!((fresh.models, fresh.fetched_at), (vec!["fresh-1".to_string()], NOW - HOUR), "untouched");
    assert!(model_list::cached(cache.path(), "keyless").is_none());
    assert_eq!(listing.reloads.load(Ordering::SeqCst), 1, "one reload for three changes");
}

#[tokio::test]
async fn a_failing_provider_keeps_its_list_and_the_others_still_land() {
    let cache = tempfile::tempdir().unwrap();
    let listing = fake();
    write(cache.path(), "stale", 25 * HOUR, &["old"]);
    write(cache.path(), "fresh", HOUR, &["f"]);
    let answers = BTreeMap::from([("gone", vec!["g1"]), ("local", vec![])]);
    let r = refresher(cache.path(), &listing, fetch_of(answers, Arc::default()));

    let changed = r.run().await;
    assert_eq!(changed, 1, "only `gone` produced a list");
    let stale = model_list::cached(cache.path(), "stale").unwrap();
    assert_eq!((stale.models, stale.fetched_at), (vec!["old".to_string()], NOW - 25 * HOUR), "kept as it was");
    assert!(model_list::cached(cache.path(), "local").is_none(), "an empty answer writes nothing");
    assert_eq!(model_list::cached(cache.path(), "gone").unwrap().models, ["g1"]);
    assert_eq!(listing.reloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unchanged_list_renews_the_time_without_a_reload() {
    let cache = tempfile::tempdir().unwrap();
    let listing = fake();
    for id in ["stale", "gone", "local"] {
        write(cache.path(), id, 25 * HOUR, &["a", "b"]);
    }
    write(cache.path(), "fresh", HOUR, &["f"]);
    let answers = BTreeMap::from([("stale", vec!["b", "a"]), ("gone", vec!["a", "b"]), ("local", vec!["a", "b", "b"])]);
    let r = refresher(cache.path(), &listing, fetch_of(answers, Arc::default()));
    assert_eq!(r.run().await, 0);
    assert_eq!(listing.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(model_list::cached(cache.path(), "stale").unwrap().fetched_at, NOW, "fresh again for 24 h");
}

#[tokio::test]
async fn no_more_than_four_providers_are_fetched_at_a_time() {
    struct Many(Registry);
    impl Listing for Many {
        fn providers(&self) -> Vec<ProviderEntry> {
            self.0.providers().filter(|p| p.id.starts_with("many-")).cloned().collect()
        }
        fn reload(&self) {}
    }
    let cache = tempfile::tempdir().unwrap();
    let settings: BTreeMap<_, _> =
        (0..12).map(|n| custom(&format!("many-{n}"), &format!("https://p{n}.example/v1"))).collect();
    let listing = Arc::new(Many(Registry::from_catalogue(embedded(), &settings).unwrap()));
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let fetch: Fetch = {
        let (running, peak) = (running.clone(), peak.clone());
        Arc::new(move |_, _| {
            let (running, peak) = (running.clone(), peak.clone());
            Box::pin(async move {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                running.fetch_sub(1, Ordering::SeqCst);
                Ok(vec!["m".to_string()])
            })
        })
    };
    let r = Refresher::with_parts(
        cache.path().to_path_buf(),
        listing,
        fetch,
        Arc::new(|_| Some(Secret::new("k"))),
        clock(),
    );
    assert_eq!(r.run().await, 12);
    assert_eq!(peak.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn the_session_start_hook_returns_before_any_fetch_finishes_and_reloads_once() {
    let cache = tempfile::tempdir().unwrap();
    let listing = fake();
    let gate = Arc::new(Semaphore::new(0));
    let started = Arc::new(AtomicUsize::new(0));
    let fetch: Fetch = {
        let (gate, started) = (gate.clone(), started.clone());
        Arc::new(move |_, _| {
            let (gate, started) = (gate.clone(), started.clone());
            Box::pin(async move {
                started.fetch_add(1, Ordering::SeqCst);
                gate.acquire().await.unwrap().forget();
                Ok(vec!["m".to_string()])
            })
        })
    };
    let hook = modellist::hook(Arc::new(refresher(cache.path(), &listing, fetch)));
    assert!(hook.wants(HookKind::SessionStart, None));
    assert!(!hook.wants(HookKind::UserPrompt, None));

    let event = HookEvent::SessionStart {
        session: SessionId("s1".into()),
        project: "p".into(),
        root: ".".into(),
        resumed: false,
    };
    // Every fetch blocks on the gate; the hook has to come back anyway.
    tokio::time::timeout(Duration::from_secs(5), hook.run(&event)).await.expect("the hook waited for the fetches");
    assert_eq!(listing.reloads.load(Ordering::SeqCst), 0, "no fetch can have finished");
    assert!(gate.available_permits() == 0);

    // A second SessionStart (a resumed or a new session) starts no second task.
    hook.run(&event).await;
    gate.add_permits(100);
    for _ in 0..200 {
        if listing.reloads.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(listing.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(started.load(Ordering::SeqCst), 4, "stale, fresh, local and gone, once each");
    for id in ["stale", "fresh", "local", "gone"] {
        assert_eq!(model_list::cached(cache.path(), id).unwrap().models, ["m"], "{id}");
    }
}
