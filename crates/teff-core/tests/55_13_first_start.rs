//! The first prompt of a fresh home gets its decision model: the list is fetched and the prompt waits.

#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::json;
use server::{Reply, Server};
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::judge_discover::PickFn;
use teff_core::judge_source::{self, Deps, PromptStart, SourceState};
use teff_core::protocol::SessionId;
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeMode;
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret, model_list};
use teff_store::{Db, TeffHome};

const TYPED_OK: &str = include_str!("../../teff-provider/tests/fixtures/decisions/probe.json");
const LIST: &str = r#"{"data":[{"id":"typesafe/jev-1.16"}]}"#;

/// The `jev-<digits.dots>` id of the list.
fn test_pick() -> PickFn {
    Arc::new(|family: Family, entries: &[ListEntry]| {
        entries.iter().find_map(|entry| {
            let tail = entry.id.rsplit('/').next()?.strip_prefix(family.as_str())?.strip_prefix('-')?;
            Some(Picked { id: entry.id.clone(), family, version: tail.to_owned(), alias: false })
        })
    })
}

/// A fresh home with no model list, and one Jev-family source behind a fake server.
struct Session {
    _tmp: tempfile::TempDir,
    home: TeffHome,
    server: Server,
    db: Arc<Db>,
    ask: Arc<Asker>,
    builder: EngineBuilder,
}

impl Session {
    async fn new(with_key: bool) -> Session {
        Session::with_pick(with_key, test_pick()).await
    }

    async fn with_pick(with_key: bool, pick: PickFn) -> Session {
        let server = Server::start(vec![Reply::status(200, LIST), Reply::status(200, TYPED_OK)]).await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let home = TeffHome::at(tmp.path().join("home"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.root()).unwrap();
        std::fs::write(home.config_toml(), "[judge]\ntimeout_ms=2000\n").unwrap();
        let prepared = teff_core::session::prepare_in(home.clone(), &root).unwrap();
        let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
        db.write(|tx| {
            tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','auto','efficient',0,0)", [])?;
            Ok(())
        })
        .unwrap();
        let sink = Arc::new(DecisionSink::new(db.clone()));
        sink.session("s1");
        let ask = Arc::new(Asker::new(Arc::new(|text: &str| text.split_whitespace().count()), Some(sink.clone())));
        ask.set_mode(JudgeMode::Auto);
        let catalogue: Catalogue = serde_json::from_value(json!({"source": "fixture", "providers": [{
            "id": "openrouter", "name": "openrouter", "base_url": server.base, "key_env": ["TEST_openrouter"],
            "format": "chat_completions", "local": false, "models": []
        }]}))
        .unwrap();
        let deps = Deps {
            catalogue,
            caps: CapabilityFile::default(),
            data: DecisionsData::default(),
            cache_dir: home.cache(),
            key: Arc::new(move |entry: &ProviderEntry| {
                (with_key && entry.id == "openrouter").then(|| Secret::new("secret".to_string()))
            }),
            row_key: Arc::new(|_| None),
            pick,
            now: Arc::new(|| 1_000_000),
        };
        let mut builder = EngineBuilder::new();
        judge_source::install_with(&mut builder, &prepared, &ask, &sink, Arc::new(move || deps.clone()));
        Session { _tmp: tmp, home, server, db, ask, builder }
    }

    async fn first_prompt(&self) {
        let hook = self.builder.get::<PromptStart>().expect("the prompt hook");
        let event = HookEvent::UserPrompt { session: SessionId("s1".into()), turn: 1, prompt: "hello".into() };
        hook.run(&event).await;
    }

    fn state(&self) -> Arc<SourceState> {
        self.builder.get::<SourceState>().expect("the source state")
    }

    fn warnings(&self) -> Vec<String> {
        self.db.flush().unwrap();
        self.db
            .read(|c| {
                let mut statement = c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
                Ok(statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    }
}

#[tokio::test]
async fn the_first_prompt_of_a_fresh_home_has_its_decision_model() {
    let session = Session::new(true).await;
    assert!(model_list::cached(&session.home.cache(), "openrouter").is_none(), "no list yet");

    session.first_prompt().await;

    assert!(session.ask.has_model_tier(), "the asker has its model tier");
    assert!(session.state().router().is_some(), "the router exists");
    let chosen = session.state().in_use().map(|c| (c.provider, c.model));
    assert_eq!(chosen, Some(("openrouter".to_string(), "typesafe/jev-1.16".to_string())));
    let list = model_list::cached(&session.home.cache(), "openrouter").expect("the list is cached");
    assert_eq!(list.models, ["typesafe/jev-1.16"]);
    let warnings = session.warnings();
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[tokio::test]
async fn with_no_key_the_prompt_does_not_wait() {
    let session = Session::new(false).await;
    tokio::time::timeout(Duration::from_secs(2), session.first_prompt()).await.expect("no wait");
    assert!(!session.state().started() && session.state().router().is_none());
    assert!(session.server.requests().is_empty());
}

/// The prompt returns well inside the 20 s bound.
async fn returns_at_once(session: &Session) {
    tokio::time::timeout(Duration::from_secs(5), session.first_prompt()).await.expect("no wait");
}

#[tokio::test]
async fn after_a_finished_resolution_no_prompt_waits() {
    let session = Session::new(true).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while session.state().router().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the resolution finishes");

    returns_at_once(&session).await;
    returns_at_once(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_prompt_does_not_wait_again() {
    // the resolution stays in `pick` until `release` is dropped
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let pick: PickFn = Arc::new(move |_: Family, _: &[ListEntry]| -> Option<Picked> {
        // a blocked worker stalls the runtime's timers, so the wait hands the worker off
        let _ = tokio::task::block_in_place(|| held.lock().unwrap().recv_timeout(Duration::from_secs(60)));
        None
    });
    let session = Session::with_pick(true, pick).await;
    // the first wait is ended by dropping its prompt, so the test does not take the whole bound
    let first = tokio::time::timeout(Duration::from_millis(500), session.first_prompt()).await;
    assert!(first.is_err(), "the first prompt waits");

    returns_at_once(&session).await;
    assert!(session.state().router().is_none(), "the resolution is still running");
    drop(release);
}

#[tokio::test]
async fn a_lost_resolution_task_does_not_hold_the_prompt() {
    let pick: PickFn = Arc::new(|_: Family, _: &[ListEntry]| -> Option<Picked> {
        panic!("the resolution task is lost")
    });
    let session = Session::with_pick(true, pick).await;

    returns_at_once(&session).await;
    returns_at_once(&session).await;
    assert!(session.state().started() && session.state().router().is_none());
}
