use std::sync::Arc;

use teff_core::index::{CodeIndex, open_code};
use teff_core::init_model::{InitDeps, parse_summary, run};
use teff_core::memory::{Filter, Memory, MemoryStore, MemoryType, NewMemory};
use teff_core::models::RoleModels;
use teff_core::session;
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_store::{Db, TeffHome, StorePaths};

const THREE: &str = r#"[{"content":"A Rust project","kind":"fact"},{"content":"Use cargo check","kind":"convention"},{"content":"Two source files","kind":"fact"}]"#;
const NEW: &str = r#"[{"content":"New summary","kind":"fact"}]"#;

struct Project {
    _tmp: tempfile::TempDir,
    deps: InitDeps,
    code: Arc<Db>,
    script: ScriptedProvider,
}

impl Project {
    fn new(replies: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn one() {}\n").unwrap();
        std::fs::write(root.join("src/other.rs"), "pub fn two() {}\n").unwrap();
        let db = Arc::new(Db::open(&StorePaths::at(tmp.path()).memory_db()).unwrap());
        let code = open_code(&StorePaths::at(tmp.path())).unwrap().db;
        let index = Arc::new(CodeIndex::open(code.clone(), root.clone()).unwrap());
        let script = ScriptedProvider::new(replies.iter().map(|text| text_reply(text)).collect());
        let deps = InitDeps {
            db,
            root,
            project: "project".into(),
            index,
            models: Arc::new(StaticModels::new(Arc::new(script.clone()))),
            session: None,
        };
        Self {
            _tmp: tmp,
            deps,
            code,
            script,
        }
    }

    fn store(&self) -> MemoryStore {
        MemoryStore::new(self.deps.db.clone())
    }
    fn memories(&self) -> Vec<Memory> {
        self.store().list(&Filter::default()).unwrap()
    }
}

#[tokio::test]
async fn happy_path_indexes_and_stores_three_init_memories_without_cli_usage() {
    let p = Project::new(&[THREE]);
    let out = run(&p.deps).await;
    assert!(
        out.lines[0].starts_with("indexed 2 files, "),
        "{:?}",
        out.lines
    );
    assert_eq!(out.indexed.unwrap().files_indexed, 2);
    assert!(
        out.lines
            .contains(&"wrote 3 memories (replaced 0 earlier)".into())
    );
    assert_eq!((out.memories_written, out.memories_replaced), (3, 0));
    assert_eq!(p.memories().len(), 3);
    assert!(
        p.memories()
            .iter()
            .all(|m| m.origin.as_deref() == Some("init")
                && m.sources == ["init"]
                && m.confidence == 1.0
                && m.compiled_at.is_none())
    );
    p.deps.db.flush().unwrap();
    let usage: i64 = p
        .deps
        .db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM usage_log", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(usage, 0);
    let reqs = p.script.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].tools.is_empty());
    assert!(reqs[0].session.is_none());
}

#[tokio::test]
async fn second_run_replaces_only_earlier_init_memories() {
    let p = Project::new(&[THREE, NEW]);
    run(&p.deps).await;
    let old_ids: Vec<_> = p.memories().iter().map(|m| m.id.clone()).collect();
    let hand = p
        .store()
        .insert(&NewMemory::new("Hand added", MemoryType::User))
        .unwrap();
    let out = run(&p.deps).await;
    assert_eq!((out.memories_written, out.memories_replaced), (1, 3));
    assert_eq!(p.memories().len(), 2);
    assert!(p.memories().iter().any(|m| m.id == hand.id));
    for id in old_ids {
        assert!(p.store().get(&id).unwrap().unwrap().deleted_at.is_some());
    }
}

#[tokio::test]
async fn invalid_twice_preserves_earlier_memories() {
    let p = Project::new(&[THREE, "[]", r#"[{"content":"token=abc","kind":"fact"}]"#]);
    run(&p.deps).await;
    let before = p.memories();
    let out = run(&p.deps).await;
    assert_eq!((out.memories_written, out.memories_replaced), (0, 0));
    assert_eq!(p.memories(), before);
    assert!(out.lines.iter().any(|l| l.contains("summary failed")));
    assert_eq!(p.script.requests().len(), 3);
}

#[tokio::test]
async fn no_model_keeps_the_index_step_and_role_hint() {
    let mut p = Project::new(&[]);
    let prepared =
        session::prepare_in(TeffHome::at(p._tmp.path().join("home")), &p.deps.root).unwrap();
    p.deps.models =
        Arc::new(RoleModels::new(Arc::new(prepared.settings), &prepared.home.cache()).unwrap());
    let out = run(&p.deps).await;
    assert_eq!(out.indexed.unwrap().files_indexed, 2);
    assert!(
        out.lines
            .iter()
            .any(|l| l.contains("orchestrator") && l.contains("model")),
        "{:?}",
        out.lines
    );
    assert!(out.lines.last().unwrap().contains("run /sot init"));
    assert!(p.memories().is_empty());
}

#[tokio::test]
async fn a_fresh_duplicate_is_skipped_case_insensitively() {
    let p = Project::new(&[THREE]);
    let hand = p
        .store()
        .insert(&NewMemory::new("A RUST PROJECT", MemoryType::Fact))
        .unwrap();
    let out = run(&p.deps).await;
    assert_eq!(out.memories_written, 2);
    assert_eq!(p.memories().len(), 3);
    assert_eq!(p.store().get(&hand.id).unwrap().unwrap(), hand);
}

#[tokio::test]
async fn an_unchanged_summary_keeps_its_deduplicated_init_rows() {
    let p = Project::new(&[THREE, THREE]);
    run(&p.deps).await;
    let before = p.memories();
    let out = run(&p.deps).await;
    assert_eq!((out.memories_written, out.memories_replaced), (0, 0));
    assert_eq!(p.memories(), before);
}

#[tokio::test]
async fn index_failure_does_not_stop_the_summary() {
    let p = Project::new(&[THREE]);
    p.code.write(|tx| {
        tx.execute_batch("CREATE TRIGGER fail_index BEFORE INSERT ON index_files BEGIN SELECT RAISE(ABORT, 'index unavailable'); END;")?;
        Ok(())
    }).unwrap();
    let out = run(&p.deps).await;
    assert!(out.indexed.is_none());
    assert!(out.lines[0].starts_with("init: indexing failed:"));
    assert_eq!(out.memories_written, 3);
    assert_eq!(p.memories().len(), 3);
}

#[tokio::test]
async fn a_failed_insert_keeps_all_earlier_init_rows() {
    let p = Project::new(&[
        r#"[{"content":"Inserted first","kind":"fact"},{"content":"Reject this","kind":"fact"}]"#,
    ]);
    for old in parse_summary(THREE).unwrap() {
        p.store().insert(&old).unwrap();
    }
    let old_ids: Vec<_> = p.memories().iter().map(|m| m.id.clone()).collect();
    p.deps.db.write(|tx| {
        tx.execute_batch("CREATE TRIGGER reject_memory BEFORE INSERT ON memories WHEN NEW.content = 'Reject this' BEGIN SELECT RAISE(ABORT, 'insert refused'); END;")?;
        Ok(())
    }).unwrap();
    let out = run(&p.deps).await;
    assert!(out.lines.iter().any(|l| l.contains("memories failed")));
    assert_eq!(out.memories_replaced, 0);
    for id in old_ids {
        assert!(p.store().get(&id).unwrap().unwrap().deleted_at.is_none());
    }
}

#[tokio::test]
async fn unreadable_source_report_is_printed() {
    let p = Project::new(&[THREE]);
    std::fs::write(p.deps.root.join("src/broken.rs"), "fn unclosed(\n").unwrap();
    let out = run(&p.deps).await;
    assert_eq!(out.indexed.unwrap().files_failed, 1);
    assert!(
        out.lines
            .contains(&"1 files could not be read; run teff index for the list".into())
    );
    assert_eq!(out.memories_written, 3);
}
