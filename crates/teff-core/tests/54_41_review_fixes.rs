//! The review fixes of the project store: no writes without a store, one link once, honest export,
//! no risk from a cut command, and provenance of deleted and outside-edited files.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::oracles::AskerRisk;
use teff_core::hooks::HookEvent;
use teff_core::links::{self, Link, Origin, Relation};
use teff_core::models::Models;
use teff_core::policy::RiskOracle;
use teff_core::protocol::{CallId, Role, ToolStatus};
use teff_core::provenance::of_file;
use teff_core::session::{Approvals, SessionOptions, export_store, open, prepare_in, remove_project};
use teff_core::testing::{ScriptedProvider, StaticModels};
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Decoded};
use teff_store::project::canonical;
use teff_store::{Db, Library, StoreKind, StorePaths, TeffHome};
use tempfile::TempDir;

struct Fx {
    _tmp: TempDir,
    base: PathBuf,
    home: TeffHome,
}

fn fx(config: &str) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path()).unwrap();
    std::fs::create_dir_all(base.join("user-home")).unwrap();
    let home = TeffHome::at_with_user_home(base.join("teff-home"), base.join("user-home"));
    home.ensure().unwrap();
    std::fs::write(home.config_toml(), format!("[judge]\nmode = 'off'\n[plan]\nenforce = false\n{config}")).unwrap();
    Fx { _tmp: tmp, base, home }
}

#[tokio::test]
async fn a_session_without_a_store_writes_nothing_in_the_folder() {
    let f = fx("[index]\nmax_files = 3\n");
    let big = f.base.join("big");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..5 {
        std::fs::write(big.join(format!("f{i}.txt")), "x").unwrap();
    }

    let prepared = prepare_in(f.home.clone(), &big).unwrap();
    assert!(prepared.no_store.is_some(), "the folder has too many files for a store");
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(|b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(Vec::new())))));
        })),
        ..Default::default()
    };
    let (front, handle) = open(prepared, options).unwrap();
    finish(front, handle).await;

    assert!(!big.join(".teff").exists(), "a refused folder is not written to");
    assert_eq!(Library::open(&f.home).unwrap().list().unwrap().len(), 1);
}

#[test]
fn a_link_held_twice_is_listed_once() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("memory.teffdb")).unwrap();
    db.write(|tx| {
        Ok(tx.execute_batch(
            "INSERT INTO memories (id, content, type, created_at, updated_at) VALUES ('old', 'a', 'fact', 1, 1);
             INSERT INTO memories (id, content, type, created_at, updated_at, supersedes) VALUES ('new', 'b', 'fact', 2, 2, 'old')",
        )?)
    })
    .unwrap();
    let link = Link {
        from: "mem:new".into(),
        rel: Relation::Supersedes,
        to: "mem:old".into(),
        origin: Origin::Recorded,
        evidence: Vec::new(),
        at: 2,
    };
    db.write(move |tx| links::add(tx, &link)).unwrap();

    let found = links::of(&db, "mem:new").unwrap();
    let superseding = found.iter().filter(|l| l.rel == Relation::Supersedes).count();
    assert_eq!(superseding, 1, "{found:?}");
}

#[test]
fn an_export_without_a_store_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = StorePaths::at(tmp.path().join("gone").join(".teff").join("state"));
    let out = tmp.path().join("out");

    let error = export_store(&paths, &out).expect_err("there is no store to export");
    assert!(error.to_string().contains("gone"), "the folder is named: {error}");
    assert!(!out.exists(), "no empty export is left");
}

#[test]
fn export_and_removal_find_the_store_of_a_home_project() {
    let f = fx("");
    let user = f.base.join("user-home");
    let prepared = prepare_in(f.home.clone(), &user).unwrap();
    assert!(prepared.no_store.is_some(), "the home folder gets no store");
    Db::open_as(&prepared.paths.memory_db(), StoreKind::Memory).map(drop).unwrap();

    let library = Library::open(&f.home).unwrap();
    let row = library.get(&prepared.project.id).unwrap().expect("the project is registered");
    let store = library.store_dir(&row.path);
    assert_eq!(store, prepared.paths.state());
    let out = f.base.join("out");
    export_store(&StorePaths::at(store.clone()), &out).unwrap();
    assert!(out.join("memory.teffdb").is_file());

    remove_project(&library, &row.id, true).unwrap();
    assert!(!store.exists(), "`rm --data` removes the fallback store");
}

#[tokio::test]
async fn a_cut_command_is_not_asked_about() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        vec![Answer {
            decoded: Decoded::Choice(0),
            probabilities: vec![0.99; 3],
            checkpoint: "fixture".into(),
            cached: false,
        }]
    }));
    let oracle = AskerRisk(Arc::new(ask));
    let long = format!("{}rm -rf build", "echo step\n".repeat(1000));

    assert_eq!(oracle.shell_risk(&long).await, None);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a cut command is never judged");
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Runs a turn that reports a finished `shell` call over the `touched` paths.
struct Touches(Vec<String>);

impl Pipeline for Touches {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let event = HookEvent::PostTool {
                session: t.session().clone(),
                turn: t.number(),
                call: CallId("c1".into()),
                role: Role::Orchestrator,
                tool: "shell".into(),
                input: json!({}),
                status: ToolStatus::Ok,
                exit_code: Some(0),
                summary: None,
                error: None,
                paths: self.0.clone(),
                touched: self.0.clone(),
                bytes_before: None,
                bytes_after: None,
                compression: None,
            };
            let shared = t.shared().clone();
            let _ = shared.hooks.fire(&event).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_deleted_and_an_untouched_tracked_file_keep_their_head_content() {
    let env = Env::new();
    git(&env.root, &["init", "-q"]);
    std::fs::write(env.root.join("gone.txt"), "one\n").unwrap();
    std::fs::write(env.root.join("kept.txt"), "two\n").unwrap();
    git(&env.root, &["add", "gone.txt", "kept.txt"]);
    git(&env.root, &["commit", "-q", "-m", "first"]);
    let gone = git(&env.root, &["rev-parse", "HEAD:gone.txt"]);
    let kept = git(&env.root, &["rev-parse", "HEAD:kept.txt"]);
    std::fs::remove_file(env.root.join("gone.txt")).unwrap();

    kit::configure(&env.home(), "auto", "", None);
    let touched = vec!["gone.txt".to_owned(), "kept.txt".to_owned(), "never.txt".to_owned()];
    let pipeline = Arc::new(Touches(touched));
    let models: Arc<dyn Models> = kit::Fleet::single(ScriptedProvider::new(vec![]));
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;

    let db = env.db();
    let changes = |path: &str| -> Vec<(String, String)> {
        of_file(&db, path).unwrap().into_iter().map(|e| (e.change.blob_before, e.change.blob_after)).collect()
    };
    assert_eq!(changes("gone.txt"), [(gone, String::new())]);
    assert_eq!(changes("kept.txt"), [(kept.clone(), kept)]);
    assert!(changes("never.txt").is_empty(), "a path that never existed has no row");
}
