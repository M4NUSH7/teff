//! `memory_write` fires once per entry a session writes, and `checkpoint` after every kernel checkpoint (47-30).

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use serde_json::json;
use teff_core::engine::{EngineBuilder, EngineError, Pipeline, Turn};
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::kernel::driver::{StageCx, Stages, drive};
use teff_core::kernel::types::{
    CheckOutcome, CheckpointRecord, KernelState, Milestone, Outcome, Size, VerifyOutcome, WorkDone,
};
use teff_core::memory::{Filter, MemoryStore, MemoryType, NewMemory, Trust};
use teff_core::protocol::ToolStatus;
use teff_core::session::{Approvals, Prepared, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_provider::StreamEvent;
use teff_store::{Db, TeffHome};

const NEW_NOTE: &str = "Login lookups are cached per session to cut latency";
const SEEDED_NOTE: &str = "Sessions expire after one hour of silence";

/// Keeps every event it sees, in the order the bus fired them.
#[derive(Default)]
struct Recorder(Mutex<Vec<HookEvent>>);

impl Recorder {
    fn events(&self) -> Vec<HookEvent> {
        self.0.lock().unwrap().clone()
    }

    fn writes(&self) -> Vec<(String, String)> {
        self.events()
            .into_iter()
            .filter_map(|ev| match ev {
                HookEvent::MemoryWrite { id, kind, .. } => Some((id, kind)),
                _ => None,
            })
            .collect()
    }
}

impl Hook for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }

    fn wants(&self, _kind: HookKind, _tool: Option<&str>) -> bool {
        true
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            self.0.lock().unwrap().push(ev.clone());
            HookReply::default()
        })
    }
}

fn project(kernel: bool) -> (tempfile::TempDir, Prepared) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = kernel;
    // No scribe run: it would call the scripted provider on its own.
    prepared.settings.config.memory.compile.session_end = false;
    prepared.settings.config.memory.compile.at_checkpoint = false;
    (temp, prepared)
}

/// One turn of a real session with a recording hook; `extra` changes the builder after the wiring.
async fn one_turn(
    kernel: bool,
    replies: Vec<Vec<StreamEvent>>,
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> (tempfile::TempDir, Arc<Recorder>) {
    let (temp, prepared) = project(kernel);
    let recorder = Arc::new(Recorder::default());
    let hook = recorder.clone();
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(replies)))));
            b.hook(hook);
            extra(b);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    // The folder goes back to the caller: the session database is read after the turn.
    (temp, recorder)
}

fn note(call: &str, text: &str) -> Vec<StreamEvent> {
    tool_reply("", &[(call, "memory", json!({"op": "note", "text": text}))])
}

/// The session's database, taken while the builder runs.
type Held = Arc<Mutex<Option<Arc<Db>>>>;

fn stored(held: &Held) -> Vec<(String, String)> {
    let db = held.lock().unwrap().clone().expect("the builder ran");
    MemoryStore::new(db)
        .list(&Filter::default())
        .unwrap()
        .into_iter()
        .map(|m| (m.content, m.id))
        .collect()
}

fn id_of(rows: &[(String, String)], content: &str) -> String {
    rows.iter().find(|(c, _)| c == content).map(|(_, id)| id.clone()).expect("the row is stored")
}

#[tokio::test]
async fn memory_tool_write_fires_memory_write() {
    let held: Held = Held::default();
    let keep = held.clone();
    let (_temp, seen) = one_turn(false, vec![note("c1", NEW_NOTE), text_reply("done")], move |b| {
        *keep.lock().unwrap() = b.db().cloned();
    })
    .await;
    let id = id_of(&stored(&held), NEW_NOTE);
    assert_eq!(seen.writes(), [(id, "decision".to_string())]);
    let events = seen.events();
    let post = events
        .iter()
        .position(|ev| matches!(ev, HookEvent::PostTool { tool, status: ToolStatus::Ok, .. } if tool == "memory"))
        .expect("the memory call ran");
    let write = events.iter().position(|ev| matches!(ev, HookEvent::MemoryWrite { .. })).unwrap();
    let end = events.iter().position(|ev| matches!(ev, HookEvent::TurnEnd { .. })).expect("the turn ended");
    assert!(post < write && write < end, "after the PostTool of the call: post {post}, write {write}, end {end}");
}

#[tokio::test]
async fn a_duplicate_upgrade_fires_once_per_write() {
    let held: Held = Held::default();
    let keep = held.clone();
    let replies = vec![note("c1", NEW_NOTE), note("c2", SEEDED_NOTE), text_reply("done")];
    let (_temp, seen) = one_turn(false, replies, move |b| {
        let db = b.db().cloned().expect("a session database");
        let mut row = NewMemory::new(SEEDED_NOTE, MemoryType::Fact);
        row.trust = Trust::Imported;
        MemoryStore::new(db.clone()).insert(&row).unwrap();
        *keep.lock().unwrap() = Some(db);
    })
    .await;
    let rows = stored(&held);
    let expected = [
        (id_of(&rows, NEW_NOTE), "decision".to_string()),
        (id_of(&rows, SEEDED_NOTE), "fact".to_string()),
    ];
    assert_eq!(seen.writes(), expected, "one event per write, in write order, with the stored row's kind");
}

#[tokio::test]
async fn no_memory_store_no_event() {
    // A slot cannot be removed, so it holds a store that saw none of this session's writes.
    let other = tempfile::tempdir().unwrap();
    let path = other.path().join("other.db");
    let (_temp, seen) = one_turn(false, vec![note("c1", NEW_NOTE), text_reply("done")], move |b| {
        b.put(Arc::new(MemoryStore::new(Arc::new(Db::open(&path).unwrap()))));
    })
    .await;
    assert!(seen.writes().is_empty(), "{:?}", seen.writes());
    assert!(seen.events().iter().any(|ev| matches!(ev, HookEvent::TurnEnd { .. })), "the turn ends normally");
}

// ---------------------------------------------------------------------------------------
// The kernel checkpoint.

/// Stages that reach one checkpoint without a model.
struct OneCheckpoint;

impl Stages for OneCheckpoint {
    fn plan<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn work<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async { Ok(WorkDone { files_written: 1 }) })
    }

    fn check<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async { CheckOutcome::Passed })
    }

    fn verify<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async { VerifyOutcome::Approved { minor: Vec::new() } })
    }

    fn checkpoint<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        let record = CheckpointRecord {
            milestone: cx.st.milestone,
            commit: Some("abc123".into()),
            evidence_ids: Vec::new(),
            minor: Vec::new(),
            rejected: Vec::new(),
            note: "ok".into(),
        };
        Box::pin(async move { Ok(record) })
    }
}

fn drive_job<'a, 'b>(t: &'a mut Turn<'b>) -> BoxFuture<'a, Outcome> {
    Box::pin(async move {
        let start = KernelState::new(&t.session().0, Size::Medium);
        drive(&OneCheckpoint, t, "fix the bug", Some(start)).await
    })
}

struct Drive(Arc<Mutex<Option<Outcome>>>);

impl Pipeline for Drive {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let outcome = drive_job(t).await;
            *self.0.lock().unwrap() = Some(outcome);
            Ok(())
        })
    }
}

#[tokio::test]
async fn kernel_checkpoint_fires_checkpoint() {
    let outcome = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Drive(outcome.clone()));
    let (_temp, seen) = one_turn(true, Vec::new(), move |b| {
        b.pipeline(pipeline);
    })
    .await;
    assert_eq!(*outcome.lock().unwrap(), Some(Outcome::Finished));
    let checkpoints: Vec<(u32, Option<String>)> = seen
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            HookEvent::Checkpoint { milestone, commit, .. } => Some((milestone, commit)),
            _ => None,
        })
        .collect();
    assert_eq!(checkpoints, [(1, Some("abc123".to_string()))]);
}
