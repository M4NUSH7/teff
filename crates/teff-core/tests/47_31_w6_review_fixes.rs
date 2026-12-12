//! The confirmed 47-W6 review findings in the core: stale injection, doubled failures, silent inserts, lost lookups (47-31).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use support::*;
use teff_core::config::{Config, Instructions, MemoryMode, Settings, TrustState, Workflow};
use teff_core::gate::MemorySource;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, Packet, PacketItem};
use teff_core::memory::harness_lookups::{PathTouch, PlanMemory};
use teff_core::memory::verify::PROMPT_GIT_CHECKS;
use teff_core::memory::{GateMemory, MemoryStore, MemoryType, NewMemory, Retrieval};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_store::{Db, new_id, now_ms};

const PROMPT: &str = "how should I format Go files with tabs?";
const PATH: &str = "src/login.rs";

/// A pipeline that returns one answer.
struct Fake(AskAnswer);

impl AskPipeline for Fake {
    fn ask(&self, _req: &AskRequest, _budget_tokens: usize) -> Result<AskAnswer, String> {
        Ok(self.0.clone())
    }
}

/// The answer a pipeline would give for these stored memory ids.
fn packet_of(ids: &[String]) -> AskAnswer {
    let items: Vec<PacketItem> = ids
        .iter()
        .map(|id| PacketItem {
            id: format!("mem:{id}"),
            date: "2026-01-01".into(),
            kind: "memory".into(),
            cite: "current".into(),
            commit: None,
            lines: vec!["a recorded line".into()],
        })
        .collect();
    let coverage = Coverage { searched: ids.len(), candidates: ids.len(), passed: ids.len() };
    let packet = Packet { items, coverage, no_record: false };
    let text = packet.render(1500);
    AskAnswer { packet, text }
}

fn retrieval(store: Arc<MemoryStore>, root: &Path, ids: &[String]) -> Retrieval {
    Retrieval::new(store, Some(asker(|_, _| yes())), 1500)
        .with_root(root.to_path_buf())
        .with_pipeline(Arc::new(Fake(packet_of(ids))))
}

fn remember(store: &MemoryStore, text: &str, source: &str) -> String {
    let mut memory = NewMemory::new(text, MemoryType::Fact);
    memory.sources = vec![source.to_string()];
    store.insert(&memory).unwrap().id
}

#[tokio::test]
async fn stale_memories_are_never_injected() {
    let (tmp, db) = open_db();
    let root = tmp.path().to_path_buf();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("src/b.rs"), "fn b() {}\n").unwrap();
    let store = Arc::new(MemoryStore::new(db).with_root(root.clone()));
    let current = remember(&store, "a is the entry point", "src/a.rs:1");
    let stale = remember(&store, "b is the entry point", "src/b.rs:1");
    std::fs::write(root.join("src/b.rs"), "fn renamed() {}\n").unwrap();
    let part = retrieval(store, &root, &[current.clone(), stale.clone()]);
    let got = part.build(PROMPT).await.expect("the current memory is still injected");
    assert!(got.contains(&current), "{got}");
    assert!(!got.contains(&stale), "a stale memory reached the prompt: {got}");
}

#[tokio::test]
async fn injection_checks_git_at_most_the_cap_per_prompt() {
    let (tmp, db) = open_db();
    let root = tmp.path().to_path_buf();
    let made = Command::new("git").arg("init").current_dir(&root).output().expect("run git");
    assert!(made.status.success(), "git init: {}", String::from_utf8_lossy(&made.stderr));
    let store = Arc::new(MemoryStore::new(db).with_root(root.clone()));
    let ids: Vec<String> = (0..PROMPT_GIT_CHECKS + 4)
        .map(|n| remember(&store, &format!("Go files use tabs, note {n}"), &format!("commit:{:040x}", n + 1)))
        .collect();
    let part = retrieval(store, &root, &ids);
    part.build(PROMPT).await;
    assert_eq!(part.git_checks(), PROMPT_GIT_CHECKS);
}

/// A failed `edit` on `PATH` a moment ago.
fn put_failure(db: &Db, error: &str) {
    let args = (new_id(), json!([PATH]).to_string(), error.to_string(), now_ms());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, paths, error, detail, created_at)
             VALUES (?1, 's1', 1, 1, 'tool', 'edit', ?2, ?3, NULL, ?4)",
            args,
        )?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn plan_failures_are_not_doubled() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    put_failure(&db, "exit 1: boom");
    let store = Arc::new(MemoryStore::new(db.clone()));
    let got = PlanMemory::new(GateMemory::new(store), db).failures(&[PATH.to_string()]);
    assert_eq!(got, [format!("edit {PATH}: exit 1: boom")]);
}

#[test]
fn insert_fires_memory_write() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let made = store.insert(&NewMemory::new("Releases are cut from main", MemoryType::Fact)).unwrap();
    assert_eq!(store.take_written(), [(made.id, "fact".to_string())]);
    assert!(store.take_written().is_empty(), "drained once");
}

fn rename(db: &Db, from: &'static str, to: &'static str) {
    db.write(move |tx| {
        tx.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), [])?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn a_failed_lookup_is_retried() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let mut config = Config::default();
    config.memory.mode = MemoryMode::Auto;
    let settings = Settings {
        config,
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    };
    let hook = PathTouch::new(db.clone(), Arc::new(settings));
    let touch = HookEvent::PostTool {
        session: SessionId("s1".into()),
        turn: 1,
        call: CallId("c1".into()),
        role: Role::Implementor,
        tool: "edit".into(),
        input: json!({}),
        status: ToolStatus::Ok,
        exit_code: None,
        summary: None,
        error: None,
        paths: vec![PATH.to_string()],
        touched: Vec::new(),
        bytes_before: None,
        bytes_after: None,
        compression: None,
    };
    rename(&db, "turn_facts", "turn_facts_away");
    let first = hook.run(&touch).await;
    assert!(first.context.is_none(), "{:?}", first.context);
    rename(&db, "turn_facts_away", "turn_facts");
    put_failure(&db, "exit 1: boom");
    let second = hook.run(&touch).await;
    assert!(second.context.is_some_and(|line| line.contains("exit 1: boom")), "the path was looked up again");
}
