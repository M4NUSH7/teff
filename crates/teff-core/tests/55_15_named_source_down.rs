//! A named decision source that is down at start is named in the notice; `auto` keeps the warning.

#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::sync::Arc;

use serde_json::json;
use server::{Reply, Server};
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::judge_discover::PickFn;
use teff_core::judge_source::{self, Deps, PromptStart};
use teff_core::protocol::{Event, SessionId, TextKind};
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeMode;
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::{Db, TeffHome};
use tokio::sync::mpsc::Receiver;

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

/// A fresh home with one Jev-family source that lists its model and answers the probe with 503.
struct Session {
    _tmp: tempfile::TempDir,
    _server: Server,
    db: Arc<Db>,
    builder: EngineBuilder,
    events: Receiver<Event>,
}

impl Session {
    async fn new(source: &str) -> Session {
        let server = Server::start(vec![Reply::status(200, LIST), Reply::status(503, "{}")]).await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let home = TeffHome::at(tmp.path().join("home"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.root()).unwrap();
        let config = format!("[judge]\ntimeout_ms=2000\nsource=\"{source}\"\n");
        std::fs::write(home.config_toml(), config).unwrap();
        let prepared = teff_core::session::prepare_in(home.clone(), &root).unwrap();
        let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
        db.write(|tx| {
            tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','auto','efficient',0,0)", [])?;
            Ok(())
        })
        .unwrap();
        let sink = Arc::new(DecisionSink::new(db.clone()));
        sink.session("s1");
        let (sender, events) = tokio::sync::mpsc::channel(16);
        sink.set_events(sender);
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
            key: Arc::new(|entry: &ProviderEntry| {
                (entry.id == "openrouter").then(|| Secret::new("secret".to_string()))
            }),
            row_key: Arc::new(|_| None),
            pick: test_pick(),
            now: Arc::new(|| 1_000_000),
        };
        let mut builder = EngineBuilder::new();
        judge_source::install_with(&mut builder, &prepared, &ask, &sink, Arc::new(move || deps.clone()));
        Session { _tmp: tmp, _server: server, db, builder, events }
    }

    async fn prompt(&self, turn: u32) {
        let hook = self.builder.get::<PromptStart>().expect("the prompt hook");
        let event = HookEvent::UserPrompt { session: SessionId("s1".into()), turn, prompt: "hello".into() };
        hook.run(&event).await;
    }

    /// The warning rows, then the transcript lines.
    fn said(&mut self) -> Vec<String> {
        self.db.flush().unwrap();
        let mut said: Vec<String> = self
            .db
            .read(|c| {
                let mut statement = c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
                Ok(statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap();
        while let Ok(event) = self.events.try_recv() {
            if let Event::Text { kind: TextKind::Finding, text, .. } = event {
                said.push(text);
            }
        }
        said
    }
}

#[tokio::test]
async fn a_named_source_down_at_start_is_named() {
    let mut session = Session::new("jev").await;

    session.prompt(1).await;
    session.prompt(2).await;

    let said = session.said();
    let down: Vec<&String> = said
        .iter()
        .filter(|t| t.contains("decisions: jev is not reachable (") && t.contains("); fixed rules answer"))
        .collect();
    assert_eq!(down.len(), 1, "{said:?}");
    assert!(down[0].contains("503"), "the reason of the probe: {said:?}");
    assert!(!said.iter().any(|t| t.contains("no decision source works")), "{said:?}");
}

#[tokio::test]
async fn auto_keeps_the_warning() {
    let mut session = Session::new("auto").await;

    session.prompt(1).await;

    let said = session.said();
    assert!(said.iter().any(|t| t.contains("no decision source works")), "{said:?}");
    assert!(!said.iter().any(|t| t.contains("is not reachable")), "{said:?}");
}
