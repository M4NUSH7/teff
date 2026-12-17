//! The orchestrator side of the `message` tool: redirect and stop, `wait`, and the digest (phase 15 unit 03, acceptance 7, 9, 10).

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use loop_common::{Env, finish, prompt, run_turn, started, until};
use serde_json::json;
use teff_core::config::AgentsCfg;
use teff_core::context::{TurnInfo, TurnPart};
use teff_core::mailbox::{Addr, Mailbox, NewMessage};
use teff_core::message_tool::{MessageTools, MessagesPart};
use teff_core::protocol::{AgentId, CallId, Event, MessageKind, Op, Role, SessionId, ToolStatus};
use teff_core::session::{Approvals, prepare_in};
use teff_core::subagents::{AgentState, Manager, SubagentResult};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_core::tool::{AgentInfo, Tool, ToolCx, ToolProvider};
use teff_store::Db;
use tokio::sync::watch;

/// The project config with `message(*)` allowed, and `message_timeout_s` set.
fn setup(home: &Path, timeout_s: u32) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['spawn(*)','read(*)','search(*)','echo(*)','message(*)']\n",
    )
    .unwrap();
    std::fs::write(home.join("workflow.json"), json!({"agents": {"message_timeout_s": timeout_s}}).to_string()).unwrap();
}

type Slot = Arc<Mutex<Option<Arc<Manager>>>>;

fn grab(slot: &Slot) -> impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static {
    let slot = slot.clone();
    move |b| *slot.lock().unwrap() = b.get::<Manager>()
}

fn call(id: &str, input: serde_json::Value) -> Vec<teff_provider::StreamEvent> {
    tool_reply("", &[(id, "message", input)])
}

/// A worker model that asks one question and, once answered, returns.
fn asking_worker() -> ScriptedProvider {
    ScriptedProvider::new(vec![
        call("q1", json!({"kind": "question", "subject": "which db?", "body": "sqlite or postgres"})),
        text_reply(&kit::worker_ret(&[], "asked")),
    ])
}

fn fleet(orch: &ScriptedProvider, implementor: Arc<dyn teff_provider::Provider>) -> Arc<kit::Fleet> {
    kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orch.clone()) as _)]),
        (Role::Implementor, vec![("i", implementor)]),
    ])
}

#[tokio::test]
async fn a_redirect_reaches_the_running_agents_next_request_and_a_finished_agent_refuses_one() {
    let env = Env::new();
    setup(&env.home(), 120);
    let orch = ScriptedProvider::new(vec![
        kit::spawn_call("s1", vec![kit::agent("implementor", "ask the db question")]),
        call("m1", json!({"agent": "implementor-1", "kind": "redirect", "text": "switch to b.rs"})),
        call("m2", json!({"id": 1, "decision": "answer", "text": "go"})),
        call("m3", json!({"wait": true})),
        call("m4", json!({"agent": "implementor-1", "kind": "redirect", "text": "again"})),
        text_reply("done"),
    ]);
    let worker = asking_worker();
    let o = kit::open(&env.home(), &env.root, fleet(&orch, Arc::new(worker.clone())), kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let second = kit::request_text(&worker.requests()[1]);
    assert_eq!(second.matches("redirect from the orchestrator: switch to b.rs").count(), 1, "{second}");
    let last = kit::request_text(orch.requests().last().unwrap());
    assert!(last.contains("redirected implementor-1") && last.contains("implementor-1 is not running"), "{last}");
    let rows = kit::rows(&env.db(), "SELECT kind, to_agent, status FROM agent_messages WHERE kind = 'redirect'");
    assert_eq!(rows, [["redirect", "implementor-1", "answered"]], "only the redirect that was delivered is recorded");
}

#[tokio::test]
async fn stop_interrupts_the_agent_and_cancels_its_open_messages() {
    let env = Env::new();
    setup(&env.home(), 120);
    let orch = ScriptedProvider::new(vec![
        kit::spawn_call("s1", vec![kit::agent("implementor", "ask the db question")]),
        call("m1", json!({"agent": "implementor-1", "kind": "stop", "text": "enough"})),
        text_reply("stopped"),
    ]);
    let worker = ScriptedProvider::new(vec![call("q1", json!({"kind": "question", "subject": "which db?"}))]);
    let slot = Slot::default();
    let o = kit::open(&env.home(), &env.root, fleet(&orch, Arc::new(worker)), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    let manager = slot.lock().unwrap().clone().unwrap();
    assert_eq!(manager.snapshot()[0].state, AgentState::Interrupted);
    finish(front, handle).await;

    let last = kit::request_text(orch.requests().last().unwrap());
    assert!(last.contains("stopped implementor-1"), "{last}");
    let rows = kit::rows(&env.db(), "SELECT kind, status FROM agent_messages ORDER BY id");
    assert_eq!(rows, [["question", "cancelled"], ["stop", "answered"]]);
}

#[tokio::test]
async fn wait_returns_on_a_timeout_a_cancel_a_new_message_a_result_and_when_no_agent_runs() {
    let env = Env::new();
    setup(&env.home(), 1);
    let held = kit::Gated::new(asking_worker(), |_| true);
    let orch = ScriptedProvider::new(vec![
        // turn 1: spawn, then the test interrupts the turn; the agent runs on
        kit::spawn_call("s1", vec![kit::agent("implementor", "hold")]),
        // turn 2: nothing happens inside the timeout
        call("w1", json!({"wait": true})),
        text_reply("nothing yet"),
        // turn 3: the test cancels the wait
        call("w2", json!({"wait": true})),
        // turn 4: the agent's question ends the wait
        call("w3", json!({"wait": true})),
        text_reply("see it"),
        // turn 5: the result, then no agent is left
        call("w4", json!({"wait": true})),
        call("w5", json!({"wait": true})),
        call("w6", json!({"wait": true})),
        text_reply("done"),
    ]);
    let o = kit::open(&env.home(), &env.root, fleet(&orch, Arc::new(held.clone())), kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "start").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    let events = run_turn(&mut front, "wait").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");

    prompt(&mut front, "wait again").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    let events = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(events.iter().any(|e| matches!(e, Event::ToolFinished { status: ToolStatus::Cancelled, .. })), "{events:?}");

    prompt(&mut front, "wait for news").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    held.release(2);
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    let events = run_turn(&mut front, "collect").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let last = kit::request_text(orch.requests().last().unwrap());
    assert!(last.contains("nothing new"), "the timeout: {last}");
    assert!(last.contains("open messages:\n#1 implementor-1 question (due in ") && last.contains("): which db?"), "the new message: {last}");
    assert!(last.contains("implementor-1 implementor ok"), "the result: {last}");
    assert!(last.contains("no agents are running"), "{last}");
}

// ---------------------------------------------------------------------------------------
// Without an engine: parked results, unseen messages and the digest.

struct Direct {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    db: Arc<Db>,
    settings: Arc<teff_core::config::Settings>,
    mailbox: Mailbox,
    manager: Arc<Manager>,
    tools: MessageTools,
    cancel: watch::Sender<bool>,
}

fn s1() -> SessionId {
    SessionId("s1".into())
}

fn direct(timeout_s: u32) -> Direct {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let home = teff_core::testing::test_home(&project);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[plan]\nenforce=false\n").unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(&home), &project).unwrap();
    let cfg = AgentsCfg { message_timeout_s: timeout_s, ..AgentsCfg::default() };
    let mut settings = prepared.settings.clone();
    settings.workflow.agents = cfg.clone();
    let (root, folder) = (prepared.project.root.clone(), dir.path().join("folder"));
    drop(prepared);
    let db = Arc::new(Db::open(&dir.path().join("mail").join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', 1, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let mailbox = Mailbox::new(db.clone(), cfg);
    mailbox.set_interactive(true);
    let manager = Manager::new(1);
    let tools = MessageTools::new(mailbox.clone(), manager.clone());
    let (cancel, _) = watch::channel(false);
    Direct { _dir: dir, root, folder, db, settings: Arc::new(settings), mailbox, manager, tools, cancel }
}

impl Direct {
    fn cx(&self) -> ToolCx {
        ToolCx {
            session: s1(),
            turn: 1,
            call: CallId("call-1".into()),
            role: Role::Orchestrator,
            agent: None,
            root: self.root.clone(),
            folder: self.folder.clone(),
            db: self.db.clone(),
            settings: self.settings.clone(),
            index: None,
            write_set: None,
            cancel: self.cancel.subscribe(),
            harness: teff_core::config::HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    fn orch(&self) -> Arc<dyn Tool> {
        self.tools.tools(&AgentInfo { role: Role::Orchestrator, depth: 0, writes: true, mcp: vec![], skills: None }).pop().unwrap()
    }

    fn post(&self, from: &str, kind: MessageKind, subject: &str, body: &str, blocking: bool) -> i64 {
        self.mailbox
            .post(NewMessage {
                session: s1(),
                from: AgentId(from.into()),
                to: Addr::Orchestrator,
                kind,
                task: None,
                subject: subject.into(),
                body: body.into(),
                detail: None,
                blocking,
            })
            .unwrap()
    }
}

#[tokio::test]
async fn wait_returns_parked_results_and_unseen_messages_once() {
    let d = direct(1);
    let wait = json!({"wait": true});

    d.manager.park(vec![SubagentResult {
        agent: AgentId("worker-1".into()),
        ok: true,
        ret: Some(json!({"summary": "renamed"})),
        summary: "renamed".into(),
        verified: Some(true),
        session: SessionId("c1".into()),
    }]);
    let out = d.orch().call(wait.clone(), &d.cx()).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert!(out.content.starts_with("worker-1 worker ok: ") && out.content.contains("renamed"), "{out:?}");
    assert!(d.manager.take_unclaimed().is_empty(), "the inbox was handed over");

    let id = d.post("worker-1", MessageKind::Question, "which db?", "sqlite or postgres", true);
    let out = d.orch().call(wait.clone(), &d.cx()).await;
    assert!(out.content.starts_with(&format!("open messages:\n#{id} worker-1 question (due in ")), "{out:?}");
    assert!(out.content.contains("sqlite or postgres"), "the body is shown: {out:?}");
    let again = d.orch().call(wait, &d.cx()).await;
    assert_eq!(again.content, "no agents are running", "a message is shown once: {again:?}");
}

#[tokio::test]
async fn list_shows_open_messages_with_bodies_and_the_cap_ends_with_more() {
    let d = direct(30);
    let none = d.orch().call(json!({"list": true}), &d.cx()).await;
    assert_eq!(none.content, "no open messages");
    for n in 0..7 {
        d.post(&format!("worker-{n}"), MessageKind::Question, &format!("q{n}"), &format!("body{n}"), true);
    }
    let out = d.orch().call(json!({"list": true}), &d.cx()).await;
    let lines: Vec<&str> = out.content.lines().collect();
    assert!(lines[0].starts_with("#1 worker-0 question (due in ") && lines[0].ends_with("): q0"), "{lines:?}");
    assert_eq!(lines[1].trim(), "body0");
    assert_eq!(lines.last(), Some(&"+2 more"), "{lines:?}");

    let bad = d.orch().call(json!({"list": true, "wait": true}), &d.cx()).await;
    assert_eq!(bad.status, ToolStatus::Failed, "one mode per call");
}

#[tokio::test]
async fn the_digest_lists_open_and_defaulted_messages_once_for_the_orchestrator_only() {
    let d = direct(1);
    let part = MessagesPart::new(d.mailbox.clone(), AgentsCfg { message_timeout_s: 1, ..AgentsCfg::default() });
    let info = |role| TurnInfo { write_set: false, session: s1(), turn: 1, role, prompt: String::new(), context_used: 0.0 };

    assert_eq!(part.render(&info(Role::Orchestrator)).await, None, "nothing to show");

    let denied = d.post("worker-3", MessageKind::Deviation, "edit docs", "SECRETBODY", true);
    let lapsed = d.post("worker-4", MessageKind::Question, "which db?", "SECRETBODY", true);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(d.mailbox.sweep(), 2);
    let cancelled = d.post("worker-5", MessageKind::Question, "never mind", "SECRETBODY", true);
    d.mailbox.cancel_agent(&AgentId("worker-5".into()));
    let open: Vec<i64> = (0..7).map(|n| d.post(&format!("worker-{n}"), MessageKind::Question, &format!("open{n}"), "SECRETBODY", true)).collect();

    assert_eq!(part.render(&info(Role::Worker)).await, None, "a subagent gets no digest");
    assert_eq!(part.render(&info(Role::Implementor)).await, None);

    let text = part.render(&info(Role::Orchestrator)).await.expect("something to show");
    assert!(!text.contains("SECRETBODY"), "ids and subjects only: {text}");
    for (n, id) in open.iter().enumerate().take(5) {
        assert!(text.contains(&format!("#{id} worker-{n} question (due in ")) && text.contains(&format!("): open{n}")), "{text}");
    }
    assert!(!text.contains("): open5") && text.contains("+2 more"), "{text}");
    assert!(text.contains(&format!("#{denied} worker-3 deviation: default applied (deny)")), "{text}");
    assert!(text.contains(&format!("#{lapsed} worker-4 question: default applied (answer)")), "{text}");
    assert!(text.contains(&format!("#{cancelled} worker-5 question: cancelled")), "{text}");

    let next = part.render(&info(Role::Orchestrator)).await.expect("the open ones remain");
    assert!(!next.contains("default applied") && !next.contains("cancelled"), "ended messages show once: {next}");
}
