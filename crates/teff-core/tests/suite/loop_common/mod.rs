//! Shared setup for the `loop_*` integration tests: a temporary project and global directory,
//! event helpers, and probe tools and hooks.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::permission::{AskWrites, PermissionRequest, Permissions, Verdict};
use teff_core::protocol::{
    ApprovalDecision, Event, FrontEnd, Op, PermissionMode, RequestId, SessionId, ToolStatus,
};
use teff_core::session::SessionHandle;
use teff_core::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};
use teff_store::{Db, rows};
use tempfile::TempDir;

pub struct Env {
    pub tmp: TempDir,
    pub root: PathBuf,
}

impl Env {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        Env { tmp, root }
    }

    pub fn home(&self) -> PathBuf {
        teff_core::testing::test_home(&self.root)
    }

    /// Keep a test of another gate or approval path independent of plan enforcement.
    pub fn without_plan(&self) {
        std::fs::create_dir_all(self.home()).unwrap();
        std::fs::write(self.home().join("config.toml"), "[plan]\nenforce = false\n").unwrap();
    }

    /// The store paths a session of this project uses.
    pub fn paths(&self) -> teff_store::StorePaths {
        teff_core::session::prepare_in(teff_store::TeffHome::at(self.home()), &self.root).unwrap().paths
    }

    /// The code index's store of this project.
    pub fn code_db(&self) -> Arc<Db> {
        teff_core::index::open_code(&self.paths()).unwrap().db
    }

    /// The project's memory store, opened again after the session ended.
    pub fn db_path(&self) -> PathBuf {
        self.paths().memory_db()
    }

    pub fn db(&self) -> Db {
        Db::open(&self.db_path()).unwrap()
    }
}

// Windows PowerShell starts in 0.9 s idle but 2.4-4 s under the parallel suite (a 9 s turn takes up to 29 s).
const WAIT: Duration = Duration::from_secs(if cfg!(windows) { 60 } else { 15 });
/// How long one planned turn may run.
pub const TURN: Duration = Duration::from_secs(if cfg!(windows) { 120 } else { 30 });

pub async fn next_event(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(WAIT, front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

/// Events up to and including the first one `stop` accepts.
pub async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let e = next_event(front).await;
        let done = stop(&e);
        out.push(e);
        if done {
            return out;
        }
    }
}

pub async fn started(front: &mut FrontEnd) -> (SessionId, Event) {
    let e = next_event(front).await;
    match &e {
        Event::SessionStarted { session, .. } => (session.clone(), e.clone()),
        other => panic!("expected SessionStarted, got {other:?}"),
    }
}

pub async fn prompt(front: &mut FrontEnd, text: &str) {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: text.into() }).await.unwrap();
}

/// Sends a prompt and collects events through `TurnEnded`.
pub async fn run_turn(front: &mut FrontEnd, text: &str) -> Vec<Event> {
    prompt(front, text).await;
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await
}

pub async fn approve(front: &mut FrontEnd, request: &RequestId, decision: ApprovalDecision) {
    front
        .ops
        .send(Op::Approval {
            request: request.clone(),
            decision,
        })
        .await
        .unwrap();
}

pub async fn finish(mut front: FrontEnd, handle: SessionHandle) {
    front.ops.send(Op::Shutdown).await.unwrap();
    until(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
}

pub fn read_session(db: &Db, session: &SessionId) -> Vec<rows::Message> {
    db.read(|c| rows::messages(c, &session.0)).unwrap()
}

// ---------------------------------------------------------------------------------------

/// What a [`ProbeTool`] saw and how it behaves.
#[derive(Default)]
pub struct Probe {
    pub actions_inputs: Mutex<Vec<Value>>,
    pub call_inputs: Mutex<Vec<Value>>,
    pub cancel_seen: AtomicBool,
    pub calls: AtomicUsize,
}

pub struct ProbeTool {
    pub def: ToolDef,
    pub probe: Arc<Probe>,
    /// The action's `ask` reason.
    pub ask: Option<String>,
    pub kind: ActionKind,
    /// The call waits until the turn is cancelled, then returns.
    pub wait_for_cancel: bool,
    pub touched: Vec<String>,
}

impl ProbeTool {
    pub fn new(name: &str, read_only: bool) -> (Self, Arc<Probe>) {
        let probe = Arc::new(Probe::default());
        let tool = ProbeTool {
            def: ToolDef {
                name: name.into(),
                description: format!("probe {name}"),
                schema: json!({"type": "object"}),
                read_only,
            },
            probe: probe.clone(),
            ask: None,
            kind: if read_only { ActionKind::Read } else { ActionKind::Write },
            wait_for_cancel: false,
            touched: Vec::new(),
        };
        (tool, probe)
    }
}

impl Tool for ProbeTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        input.to_string()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        self.probe.actions_inputs.lock().unwrap().push(input.clone());
        let mut a = Action::new(self.kind, format!("{} {input}", self.def.name));
        a.ask = self.ask.clone();
        Ok(vec![a])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            self.probe.calls.fetch_add(1, Ordering::SeqCst);
            self.probe.call_inputs.lock().unwrap().push(input.clone());
            if self.wait_for_cancel {
                let mut cancel = cx.cancel.clone();
                while !*cancel.borrow_and_update() {
                    if cancel.changed().await.is_err() {
                        break;
                    }
                }
                self.probe.cancel_seen.store(true, Ordering::SeqCst);
                let mut out = ToolOutput::failed("interrupted");
                out.status = ToolStatus::Cancelled;
                return out;
            }
            let mut out = ToolOutput::ok(format!("ran {}", self.def.name)).with_summary("probe");
            out.touched = self
                .touched
                .iter()
                .map(|p| teff_core::tool::Touched {
                    path: p.clone(),
                    change: teff_core::tool::Change::Modified,
                })
                .collect();
            out
        })
    }
}

pub struct Tools(pub Vec<Arc<dyn Tool>>);

impl ToolProvider for Tools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        self.0.clone()
    }
}

// ---------------------------------------------------------------------------------------

type HookFn = dyn Fn(&HookEvent) -> HookReply + Send + Sync;

pub struct FnHook {
    pub name: String,
    pub kinds: Vec<HookKind>,
    pub f: Box<HookFn>,
}

impl FnHook {
    pub fn new(
        name: &str,
        kinds: &[HookKind],
        f: impl Fn(&HookEvent) -> HookReply + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(FnHook {
            name: name.into(),
            kinds: kinds.to_vec(),
            f: Box::new(f),
        })
    }
}

impl Hook for FnHook {
    fn name(&self) -> &str {
        &self.name
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        self.kinds.contains(&kind)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move { (self.f)(ev) })
    }
}

/// `AskWrites` that counts `remember` calls.
#[derive(Default)]
pub struct CountingPolicy {
    pub remembered: AtomicUsize,
}

impl Permissions for CountingPolicy {
    fn check<'a>(&'a self, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        AskWrites.check(req)
    }

    fn remember(&self, _req: &PermissionRequest<'_>) {
        self.remembered.fetch_add(1, Ordering::SeqCst);
    }

    fn initial_mode(&self) -> PermissionMode {
        PermissionMode::Manual
    }

    fn set_mode(&self, _mode: PermissionMode) -> Result<(), String> {
        Ok(())
    }
}
