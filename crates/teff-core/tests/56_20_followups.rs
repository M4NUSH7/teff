//! A recent failed Google probe is named at the next start, and a file rejected for its content still gets a row.

#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use server::{Reply, Server};
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::index::{CodeIndex, view};
use teff_core::judge_discover::PickFn;
use teff_core::judge_source::{self, CACHE_FILE, Deps, PromptStart};
use teff_core::protocol::{Event, SessionId, TextKind};
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeMode;
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::{Db, StoreKind, StorePaths, TeffHome};

const MODEL: &str = "gemini-decision-2";

/// What a session with `source = "google"` says when the list is cached and the last probe of the model failed.
async fn said_after_a_failed_probe() -> Vec<String> {
    let server = Server::start(vec![Reply::status(503, "{}")]).await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let home = TeffHome::at(tmp.path().join("home"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    std::fs::write(home.config_toml(), "[judge]\ntimeout_ms=2000\nsource=\"google\"\n").unwrap();

    let list = teff_provider::model_list::path(&home.cache(), "google");
    std::fs::create_dir_all(list.parent().unwrap()).unwrap();
    std::fs::write(&list, json!({"fetched_at": 999_990, "models": [MODEL]}).to_string()).unwrap();
    let probe = json!({"provider": "google", "id": MODEL, "ok": false, "reason": "HTTP 503 from the probe",
        "at": 999_900, "key_tag": judge_source::key_tag(&["secret"])});
    std::fs::write(home.cache().join(CACHE_FILE), json!({"found": [], "probes": [probe]}).to_string()).unwrap();

    let prepared = teff_core::session::prepare_in(home.clone(), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','auto','efficient',0,0)", [])?;
        Ok(())
    })
    .unwrap();
    let sink = Arc::new(DecisionSink::new(db.clone()));
    sink.session("s1");
    let (sender, mut events) = tokio::sync::mpsc::channel(16);
    sink.set_events(sender);
    let ask = Arc::new(Asker::new(Arc::new(|text: &str| text.split_whitespace().count()), Some(sink.clone())));
    ask.set_mode(JudgeMode::Auto);
    let catalogue: Catalogue = serde_json::from_value(json!({"source": "fixture", "providers": [{
        "id": "google", "name": "google", "base_url": server.base, "key_env": ["TEST_google"],
        "format": "gemini", "local": false, "models": []
    }]}))
    .unwrap();
    let pick: PickFn = Arc::new(|family: Family, entries: &[ListEntry]| {
        entries
            .iter()
            .find(|entry| family == Family::GeminiDecision && entry.id.ends_with(MODEL))
            .map(|entry| Picked { id: entry.id.clone(), family, version: "2".to_owned(), alias: false })
    });
    let deps = Deps {
        catalogue,
        caps: CapabilityFile::default(),
        data: DecisionsData::default(),
        cache_dir: home.cache(),
        key: Arc::new(|entry: &ProviderEntry| (entry.id == "google").then(|| Secret::new("secret".to_string()))),
        row_key: Arc::new(|_| None),
        pick,
        now: Arc::new(|| 1_000_000),
    };
    let mut builder = EngineBuilder::new();
    judge_source::install_with(&mut builder, &prepared, &ask, &sink, Arc::new(move || deps.clone()));

    let hook = builder.get::<PromptStart>().expect("the prompt hook");
    let event = HookEvent::UserPrompt { session: SessionId("s1".into()), turn: 1, prompt: "hello".into() };
    hook.run(&event).await;

    db.flush().unwrap();
    let mut said: Vec<String> = db
        .read(|c| {
            let mut statement = c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
            Ok(statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    while let Ok(event) = events.try_recv() {
        if let Event::Text { kind: TextKind::Finding, text, .. } = event {
            said.push(text);
        }
    }
    said
}

#[tokio::test]
async fn a_recent_failed_google_probe_is_named() {
    let said = said_after_a_failed_probe().await;
    assert!(
        said.iter().any(|t| t.contains("decisions: google is not reachable (HTTP 503 from the probe")),
        "{said:?}"
    );
    assert!(!said.iter().any(|t| t.contains("no decision source works")), "{said:?}");
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// `(path, has a language)` of the named files that have a row.
fn rows(code: &Db) -> Vec<(String, bool)> {
    code.read(|c| {
        let mut stmt = c.prepare("SELECT path, lang IS NOT NULL FROM index_files WHERE path IN ('min.js', 'raw.rs') ORDER BY path")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

/// A checkout of one source file with a store beside it.
fn checkout(tmp: &Path) -> (std::path::PathBuf, Arc<Db>, CodeIndex) {
    let root = tmp.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.rs"), "pub fn a() {}\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let code = Arc::new(Db::open_as(&StorePaths::at(tmp.join("store")).code_db(), StoreKind::Code).unwrap());
    let index = CodeIndex::open(code.clone(), root.clone()).unwrap();
    (root, code, index)
}

fn add_rejected_files(root: &Path) {
    std::fs::write(root.join("min.js"), format!("var a = 1;{}\n", "a = a + 1;".repeat(3000))).unwrap();
    std::fs::write(root.join("raw.rs"), [0xff_u8, 0xfe, 0x00, b'\n']).unwrap();
}

fn rejected() -> Vec<(String, bool)> {
    vec![("min.js".to_owned(), false), ("raw.rs".to_owned(), false)]
}

#[test]
fn a_small_change_writes_a_row_for_a_file_rejected_for_its_content() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, code, index) = checkout(tmp.path());
    index.ensure().unwrap();
    add_rejected_files(&root);
    view::reconcile(&index).unwrap();
    assert_eq!(rows(&code), rejected());
    assert_eq!(index.dump().unwrap(), index.reference_dump().unwrap());
}

#[test]
fn a_whole_view_writes_a_row_for_a_file_rejected_for_its_content() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, code, index) = checkout(tmp.path());
    add_rejected_files(&root);
    view::reconcile(&index).unwrap();
    assert_eq!(rows(&code), rejected());
}
