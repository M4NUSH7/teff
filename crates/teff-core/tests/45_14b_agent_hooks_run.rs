//! Agent hooks run: a boundary event starts the named agent at depth 1 in the background, under a budget and a turn cap, and a stored memory fires `memory_write`.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use kit::{Fleet, Gated};
use serde_json::json;
use teff_core::config::{Hook as HookCfg, HookEvent as CfgEvent};
use teff_core::engine::EngineBuilder;
use teff_core::hookrun::HookRunner;
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
use teff_core::protocol::{AgentId, FrontEnd, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::subagents::hook_agent::AgentHooks;
use teff_core::subagents::Manager;
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_core::tool::WriteSet;
use teff_provider::{StreamEvent, Usage};
use teff_store::Db;

const TURN_END_SCRIBE: &str = "[[hooks]]\nevent = \"turn_end\"\nagent = \"scribe\"\n";
const TURN_END_WATCHER: &str = "[[hooks]]\nevent = \"turn_end\"\nagent = \"watcher\"\n";
const WATCHER_FILE: &str = "explore.watcher.toml";

type Grabbed = Arc<Mutex<Option<(Arc<Manager>, Arc<HookRunner>, Arc<Db>)>>>;

struct Rig {
    _env: loop_common::Env,
    front: FrontEnd,
    handle: SessionHandle,
    session: SessionId,
    manager: Arc<Manager>,
    runner: Arc<HookRunner>,
    db: Arc<Db>,
    script: ScriptedProvider,
    gated: Gated,
}

impl Rig {
    /// A session whose global folder holds `agents` and whose config holds `hooks`; `hold` keeps every agent request unanswered until `release`.
    async fn open(agents: &[(&str, &str)], hooks: &str, steps: Vec<Vec<StreamEvent>>, hold: bool) -> Rig {
        Self::open_with(agents, hooks, steps, hold, |_| {}).await
    }

    async fn open_with(
        agents: &[(&str, &str)],
        hooks: &str,
        steps: Vec<Vec<StreamEvent>>,
        hold: bool,
        extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
    ) -> Rig {
        let env = loop_common::Env::new();
        kit::configure(&env.home(), "manual", hooks, None);
        for (name, text) in agents {
            write_agent(&env.home(), name, text);
        }
        let script = ScriptedProvider::new(steps);
        let gated = Gated::subagents(script.clone());
        if !hold {
            gated.release(1000);
        }
        let slot = Grabbed::default();
        let into = slot.clone();
        let o = kit::open(&env.home(), &env.root, Fleet::single(gated.clone()), kit::direct_ask(), Approvals::DenyAll, move |b| {
            let found = (b.get::<Manager>().unwrap(), b.get::<HookRunner>().unwrap(), b.db().unwrap().clone());
            *into.lock().unwrap() = Some(found);
            extra(b);
        });
        let (mut front, handle) = (o.front, o.handle);
        let (session, _) = loop_common::started(&mut front).await;
        let (manager, runner, db) = slot.lock().unwrap().take().expect("the wiring ran");
        Rig { _env: env, front, handle, session, manager, runner, db, script, gated }
    }

    async fn turn(&mut self, prompt: &str) {
        loop_common::run_turn(&mut self.front, prompt).await;
    }

    fn agent_calls(&self) -> usize {
        kit::agent_requests(&self.script).len()
    }

    /// The status row of the hook named `agent:{name}`.
    fn status(&self, name: &str) -> teff_core::hookrun::HookStatus {
        let wanted = format!("agent:{name}");
        self.runner.last().into_iter().find(|s| s.name == wanted).unwrap_or_else(|| panic!("no status row {wanted}"))
    }

    /// Builds the hook directly from a list of agent names on `event`.
    fn hook_on(&self, event: CfgEvent, name: &str) -> AgentHooks {
        let cfg = HookCfg { event, matcher: None, run: String::new(), timeout_ms: 5000, fail_closed: false, agent: Some(name.into()) };
        AgentHooks::new(self.manager.clone(), vec![cfg], Some(self.runner.clone()), Some(self.db.clone()))
    }

    async fn finish(self) {
        self.gated.release(1000);
        loop_common::finish(self.front, self.handle).await;
    }
}

fn write_agent(home: &Path, name: &str, text: &str) {
    let dir = home.join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn wait_idle(rig: &Rig) {
    wait_for("an agent row", || !rig.manager.snapshot().is_empty()).await;
    wait_for("the agent to end", || rig.manager.snapshot().iter().all(|r| !r.state.active())).await;
}

/// A tool-call reply whose usage costs `usd`.
fn costly(id: &str, usd: f64) -> Vec<StreamEvent> {
    tool_reply("", &[(id, "echo", json!({"text": "again"}))])
        .into_iter()
        .map(|e| match e {
            StreamEvent::Usage(u) => StreamEvent::Usage(Usage { cost_usd: Some(usd), ..u }),
            other => other,
        })
        .collect()
}

fn echo_reply(id: &str) -> Vec<StreamEvent> {
    tool_reply("", &[(id, "echo", json!({"text": "again"}))])
}

#[tokio::test]
async fn a_turn_end_agent_hook_starts_the_agent_at_depth_one() {
    let mut rig = Rig::open(&[], TURN_END_SCRIBE, vec![text_reply("one"), text_reply("noted")], false).await;
    rig.turn("go").await;
    wait_for("the hook agent's request", || rig.agent_calls() == 1).await;

    let request = &kit::agent_requests(&rig.script)[0];
    assert!(kit::request_text(request).contains("scope: hook turn_end:"), "{}", kit::request_text(request));
    assert!(!kit::has_tool(request, "spawn"), "an agent at depth 1 has no spawn tool");
    let rows = rig.manager.snapshot();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].agent.0.starts_with("scribe-"), "{:?}", rows[0].agent);
    rig.finish().await;
}

#[tokio::test]
async fn the_hook_reply_is_empty_and_returns_before_the_agent_ends() {
    let mut rig = Rig::open(&[], "", vec![text_reply("one"), text_reply("noted")], true).await;
    rig.turn("go").await;
    let hook = rig.hook_on(CfgEvent::TurnEnd, "scribe");

    let reply = hook.run(&HookEvent::TurnEnd { session: rig.session.clone(), turn: 9 }).await;
    assert!(reply.decision.is_none() && reply.reason.is_none() && reply.input.is_none() && reply.context.is_none(), "{reply:?}");
    wait_for("the hook agent's request", || rig.agent_calls() == 1).await;
    let rows = rig.manager.snapshot();
    assert!(rows.len() == 1 && rows[0].state.active(), "the agent is still running: {rows:?}");
    rig.finish().await;
}

#[tokio::test]
async fn the_next_turn_is_not_blocked() {
    let mut rig = Rig::open(&[], TURN_END_SCRIBE, vec![text_reply("one"), text_reply("noted"), text_reply("two")], true).await;
    rig.turn("go").await;
    wait_for("the hook agent's request", || rig.agent_calls() == 1).await;

    rig.turn("again").await;
    let rows = rig.manager.snapshot();
    assert!(rows.len() == 1 && rows[0].state.active(), "the agent still runs after the second turn: {rows:?}");
    rig.finish().await;
}

#[tokio::test]
async fn the_default_budget_applies_when_the_file_sets_none() {
    let steps = |n: usize| {
        let mut steps = vec![text_reply("one")];
        steps.extend((0..n).map(|i| costly(&format!("e{i}"), 0.06)));
        steps
    };
    let plain = "description = \"Watches\"\nmax_turns = 6\nreturns = \"text\"\n";
    let mut rig = Rig::open(&[(WATCHER_FILE, plain)], TURN_END_WATCHER, steps(8), false).await;
    rig.turn("go").await;
    wait_idle(&rig).await;
    assert_eq!(rig.agent_calls(), 2, "0.06 then 0.12 passes the default 0.10 after two calls");
    rig.finish().await;

    let own = "description = \"Watches\"\nmax_turns = 6\nreturns = \"text\"\nbudget_usd = 0.5\n";
    let mut rig = Rig::open(&[(WATCHER_FILE, own)], TURN_END_WATCHER, steps(8), false).await;
    rig.turn("go").await;
    wait_idle(&rig).await;
    assert_eq!(rig.agent_calls(), 6, "the file's own 0.5 is kept, so only the turn cap of 6 stops it");
    rig.finish().await;
}

#[tokio::test]
async fn the_turn_cap_comes_from_the_agent_file() {
    let file = "description = \"Watches\"\nmax_turns = 2\nreturns = \"text\"\n";
    let mut steps = vec![text_reply("one")];
    steps.extend((0..6).map(|i| echo_reply(&format!("e{i}"))));
    let mut rig = Rig::open(&[(WATCHER_FILE, file)], TURN_END_WATCHER, steps, false).await;
    rig.turn("go").await;
    wait_idle(&rig).await;
    assert_eq!(rig.agent_calls(), 2, "two model calls, then the cap");
    rig.finish().await;
}

#[tokio::test]
async fn a_second_event_while_running_is_skipped() {
    let mut rig = Rig::open(&[], TURN_END_SCRIBE, vec![text_reply("one"), text_reply("noted"), text_reply("two")], true).await;
    rig.turn("go").await;
    wait_for("the hook agent's request", || rig.agent_calls() == 1).await;

    rig.turn("again").await;
    wait_for("the skip status", || rig.status("scribe").detail.as_deref() == Some("skipped: previous run still going")).await;
    assert_eq!(rig.manager.snapshot().len(), 1, "no second agent");
    assert_eq!(rig.agent_calls(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_held_lease_skips_the_run() {
    let writer = "description = \"Writes notes\"\nwrite = [\"docs/**\"]\nreturns = \"text\"\n";
    let hooks = "[[hooks]]\nevent = \"turn_end\"\nagent = \"writer\"\n";
    let mut rig = Rig::open(&[("worker.writer.toml", writer)], hooks, vec![text_reply("one"), text_reply("noted")], false).await;
    let held = WriteSet { entries: vec!["docs/".into()] };
    assert!(rig.manager.leases().try_acquire(&AgentId("worker-9".into()), &held), "another writer takes the lease first");

    rig.turn("go").await;
    wait_for("the skip status", || rig.status("writer").detail.as_deref().is_some_and(|d| d.starts_with("skipped:"))).await;
    let detail = rig.status("writer").detail.unwrap();
    assert!(detail.contains("worker-9"), "the status names the holder: {detail}");
    assert!(rig.manager.snapshot().is_empty(), "no agent started: {:?}", rig.manager.snapshot());
    assert_eq!(rig.agent_calls(), 0);
    rig.finish().await;
}

#[tokio::test]
async fn a_hook_started_agent_triggers_no_hook() {
    let hooks = format!("{TURN_END_SCRIBE}[[hooks]]\nevent = \"subagent_stop\"\nagent = \"scribe\"\n");
    let mut rig = Rig::open(&[], &hooks, vec![text_reply("one"), text_reply("noted"), text_reply("extra"), text_reply("extra")], false).await;
    rig.turn("go").await;
    wait_for("the hook agent", || rig.manager.snapshot().len() == 1).await;
    wait_idle(&rig).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(rig.manager.snapshot().len(), 1, "its subagent_stop started nothing: {:?}", rig.manager.snapshot());
    assert_eq!(rig.agent_calls(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn the_result_is_not_in_the_inbox_but_in_the_status() {
    let reply = format!("summary-start {}", "word ".repeat(60));
    let mut rig = Rig::open(&[], TURN_END_SCRIBE, vec![text_reply("one"), text_reply(&reply)], false).await;
    rig.turn("go").await;
    wait_idle(&rig).await;
    wait_for("the status detail", || rig.status("scribe").detail.is_some()).await;

    assert!(rig.manager.take_unclaimed().is_empty(), "the lead's inbox stays empty");
    let status = rig.status("scribe");
    let detail = status.detail.clone().expect("a detail");
    assert!(status.ok, "{status:?}");
    assert!(detail.chars().count() <= 200 && detail.starts_with("summary-start"), "{detail}");
    assert!(reply.starts_with(&detail), "the detail is the start of the summary: {detail}");
    rig.finish().await;
}

#[tokio::test]
async fn a_failed_agent_logs_an_error_row() {
    let file = "description = \"Watches\"\nmax_turns = 1\nreturns = \"text\"\n";
    let mut rig = Rig::open(&[(WATCHER_FILE, file)], TURN_END_WATCHER, vec![text_reply("one"), echo_reply("e1"), text_reply("never asked")], false).await;
    rig.turn("go").await;
    wait_idle(&rig).await;
    wait_for("the failed status", || !rig.status("watcher").ok).await;

    rig.db.flush().unwrap();
    let rows = kit::rows(&rig.db, "SELECT kind, message FROM errors WHERE kind = 'hook'");
    assert!(rows.iter().any(|r| r[1].contains("watcher")), "an error row of kind hook names the agent: {rows:?}");
    rig.finish().await;
}

/// Records each `memory_write` it sees; after `delay` it sets `ended`.
struct MemoryWatch {
    delay: Duration,
    ended: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl Hook for MemoryWatch {
    fn name(&self) -> &str {
        "memory-watch"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::MemoryWrite
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::MemoryWrite { session, id, kind } = ev {
                self.seen.lock().unwrap().push((session.0.clone(), id.clone(), kind.clone()));
            }
            tokio::time::sleep(self.delay).await;
            self.ended.store(true, Ordering::SeqCst);
            HookReply::default()
        })
    }
}

type StoreSlot = Arc<Mutex<Option<Arc<MemoryStore>>>>;

async fn with_memory_watch(delay: Duration) -> (Rig, Arc<MemoryStore>, Arc<AtomicBool>, Arc<Mutex<Vec<(String, String, String)>>>) {
    let (ended, seen, slot) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())), StoreSlot::default());
    let (watch, into) = (MemoryWatch { delay, ended: ended.clone(), seen: seen.clone() }, slot.clone());
    let rig = Rig::open_with(&[], "", vec![text_reply("one")], false, move |b| {
        *into.lock().unwrap() = b.get::<MemoryStore>();
        b.hook(Arc::new(watch));
    })
    .await;
    let store = slot.lock().unwrap().clone().expect("the memory store is installed");
    (rig, store, ended, seen)
}

#[tokio::test]
async fn memory_write_fires_after_an_insert() {
    // The store alone: the notifier gets the id, the kind and the session of the first `session:turn` source.
    let dir = tempfile::tempdir().unwrap();
    let alone = MemoryStore::new(Arc::new(Db::open(&dir.path().join("teff.db")).unwrap()));
    let got: Arc<Mutex<Vec<teff_core::memory::MemoryWritten>>> = Arc::default();
    let sink = got.clone();
    alone.set_notifier(Arc::new(move |w| sink.lock().unwrap().push(w)));
    let mut note = NewMemory::new("the parser lives in a.rs", MemoryType::Fact);
    note.sources = vec!["sess-77:3".into()];
    let made = alone.insert(&note).unwrap();
    let first = got.lock().unwrap().first().cloned().expect("the notifier ran after the insert");
    assert_eq!((first.id.as_str(), first.kind.as_str(), first.session.as_deref()), (made.id.as_str(), "fact", Some("sess-77")));

    // The engine: the hook bus sees `MemoryWrite` without waiting for a turn boundary.
    let (rig, store, _, seen) = with_memory_watch(Duration::ZERO).await;
    let made = store.insert(&NewMemory::new("tests live in tests/", MemoryType::Convention)).unwrap();
    wait_for("the memory_write event", || !seen.lock().unwrap().is_empty()).await;
    let (session, id, kind) = seen.lock().unwrap()[0].clone();
    assert_eq!((id.as_str(), kind.as_str(), session.as_str()), (made.id.as_str(), "convention", ""), "no source names a session");
    rig.finish().await;
}

#[tokio::test]
async fn a_memory_write_hook_does_not_delay_the_insert() {
    let (rig, store, ended, _) = with_memory_watch(Duration::from_millis(1500)).await;
    store.insert(&NewMemory::new("the build is cargo check", MemoryType::Fact)).unwrap();
    assert!(!ended.load(Ordering::SeqCst), "insert returned before the slow hook ended");
    wait_for("the slow hook to run and end", || ended.load(Ordering::SeqCst)).await;
    rig.finish().await;
}
