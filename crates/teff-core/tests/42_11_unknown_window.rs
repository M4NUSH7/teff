//! A model with no catalogue window: the assumed and the learned window, stored in the cache folder.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::window::{WindowStore, effective_for, effective_window};
use teff_core::models::Models;
use teff_core::protocol::{Event, Op, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, test_home};
use teff_provider::ModelEntry;
use teff_provider::fallback::ModelKey;

fn key() -> ModelKey {
    ModelKey { provider: "p".into(), model: "m".into() }
}

#[test]
fn catalogue_window_wins() {
    assert_eq!(effective_window(200_000, Some(5), 64_000), 200_000);
}

#[test]
fn learned_beats_assumed() {
    assert_eq!(effective_window(0, Some(32_000), 64_000), 32_000);
}

#[test]
fn assumed_when_nothing_known() {
    assert_eq!(effective_window(0, None, 64_000), 64_000);
}

#[test]
fn missing_file_is_empty_store() {
    let dir = tempfile::tempdir().unwrap();
    let (store, note) = WindowStore::open(dir.path());
    assert_eq!(store.get(&key()), None);
    assert_eq!(note, None);
}

#[test]
fn corrupt_file_is_empty_store_with_note() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("windows.json"), "{").unwrap();
    let (store, note) = WindowStore::open(dir.path());
    assert_eq!(store.get(&key()), None);
    assert!(note.is_some_and(|n| !n.is_empty() && !n.contains('\n')));
}

#[test]
fn overflow_stores_ninety_percent() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, _) = WindowStore::open(dir.path());
    store.learn_overflow(&key(), 100_000).unwrap();
    assert_eq!(store.get(&key()), Some(90_000));
}

#[test]
fn overflow_never_raises() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, _) = WindowStore::open(dir.path());
    store.learn_overflow(&key(), 100_000).unwrap();
    store.learn_overflow(&key(), 120_000).unwrap();
    assert_eq!(store.get(&key()), Some(90_000));
    store.learn_overflow(&key(), 50_000).unwrap();
    assert_eq!(store.get(&key()), Some(45_000));
}

#[test]
fn success_never_lowers_below_input() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, _) = WindowStore::open(dir.path());
    store.learn_overflow(&key(), 50_000).unwrap();
    assert_eq!(store.get(&key()), Some(45_000));
    store.learn_success(&key(), 60_000).unwrap();
    assert_eq!(store.get(&key()), Some(60_000));
}

#[test]
fn file_round_trips_and_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let other = ModelKey { provider: "q".into(), model: "n".into() };
    let (mut store, _) = WindowStore::open(dir.path());
    store.learn_overflow(&key(), 100_000).unwrap();
    store.learn_overflow(&other, 20_000).unwrap();
    let (again, note) = WindowStore::open(dir.path());
    assert_eq!(note, None);
    assert_eq!((again.get(&key()), again.get(&other)), (Some(90_000), Some(18_000)));
    assert!(dir.path().join("windows.json").is_file());
    assert!(!dir.path().join("windows.json.tmp").exists());
    let text = std::fs::read_to_string(dir.path().join("windows.json")).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["p/m"], 90_000);
}

/// Asks `effective_for` from inside a turn, where a `Shared` exists, for a model whose catalogue window is 0.
struct Ask {
    entry: ModelEntry,
    answer: Arc<Mutex<Option<(bool, u64)>>>,
}

impl Pipeline for Ask {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let shared = t.shared();
            let enabled = shared.settings.workflow.kernel.enabled;
            *self.answer.lock().unwrap() = Some((enabled, effective_for(shared, &key(), &self.entry)));
            Ok(())
        })
    }
}

#[tokio::test]
async fn disabled_kernel_returns_catalogue() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let home = test_home(&root);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[local]\njudge='off'\n[plan]\nenforce=false\n").unwrap();
    let entry = StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).with_window(0).pick(Role::Worker).unwrap().entry;
    assert_eq!(entry.context, 0);
    let answer = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Ask { entry, answer: answer.clone() });
    let (mut front, handle) = engine_with(&root, ScriptedProvider::new(vec![]), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let wait = Duration::from_secs(60);
    loop {
        let event = tokio::time::timeout(wait, front.events.recv()).await.expect("event").expect("open");
        if matches!(event, Event::SessionStarted { .. }) {
            break;
        }
    }
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "go".into() }).await.unwrap();
    loop {
        let event = tokio::time::timeout(wait, front.events.recv()).await.expect("event").expect("open");
        if matches!(event, Event::TurnEnded { .. }) {
            break;
        }
    }
    front.ops.send(Op::Shutdown).await.unwrap();
    handle.wait().await.unwrap();
    assert_eq!(*answer.lock().unwrap(), Some((false, 0)));
}
