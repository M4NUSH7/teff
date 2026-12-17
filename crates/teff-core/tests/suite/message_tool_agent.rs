//! The agent side of the `message` tool over a real store, mailbox and contract book (phase 15 unit 03, acceptance 1-6 and 11).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::config::AgentsCfg;
use teff_core::contract::{Contract, ContractBook, DeviationGate};
use teff_core::gate::LeaseCheck;
use teff_core::mailbox::{Addr, Mailbox, Message, NewMessage};
use teff_core::message_tool::{MessageTools, WaiterProbe};
use teff_core::protocol::{AgentId, CallId, DecidedBy, Decision, MessageKind, MessageStatus, PermissionMode, Role, SessionId, ToolStatus};
use teff_core::session::prepare_in;
use teff_core::subagents::{Leases, Manager, SpawnRequest, SubRole};
use teff_core::tool::{AgentInfo, Tool, ToolCx, ToolOutput, ToolProvider, WriteSet};
use teff_gate::ask::Asker;
use teff_store::Db;
use tokio::sync::watch;

use crate::policy_common;

struct Kit {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    db: Arc<Db>,
    settings: Arc<teff_core::config::Settings>,
    mailbox: Mailbox,
    book: Arc<ContractBook>,
    leases: Arc<Leases>,
    manager: Arc<Manager>,
    tools: MessageTools,
    cancel: watch::Sender<bool>,
}

fn s1() -> SessionId {
    SessionId("s1".into())
}

fn kit(timeout_s: u32, cap: u32, interactive: bool) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let home = teff_core::testing::test_home(&project);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[plan]\nenforce=false\n").unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(&home), &project).unwrap();
    let cfg = AgentsCfg { message_timeout_s: timeout_s, max_messages_per_agent: cap, ..AgentsCfg::default() };
    let mut settings = prepared.settings.clone();
    settings.workflow.agents = cfg.clone();
    let settings = Arc::new(settings);
    let (root, folder) = (prepared.project.root.clone(), dir.path().join("folder"));
    drop(prepared);

    let db = Arc::new(Db::open(&dir.path().join("mail").join("teff.db")).unwrap());
    db.write(|tx| {
        for (id, parent, role) in [("s1", None, "orchestrator"), ("c1", Some("s1"), "worker")] {
            tx.execute(
                "INSERT INTO sessions (id, parent_id, role, mode, output_style, created_at, updated_at) VALUES (?1, ?2, ?3, 'manual', 'efficient', 1, 1)",
                (id, parent, role),
            )?;
        }
        Ok(())
    })
    .unwrap();
    let mailbox = Mailbox::new(db.clone(), cfg);
    mailbox.set_interactive(interactive);
    let manager = Manager::new(1);
    mailbox.add_responders(Arc::new(WaiterProbe::new(manager.clone())));
    let book = Arc::new(ContractBook::new(db.clone()));
    let leases = Arc::new(Leases::new());
    let asker = Asker::new(Arc::new(|s: &str| s.split_whitespace().count()), None);
    let gate = Arc::new(DeviationGate::new(Arc::new(asker), mailbox.clone(), book.clone(), settings.clone(), leases.clone()));
    let tools = MessageTools::new(mailbox.clone(), manager.clone()).with_gate(gate).with_book(book.clone());
    let (cancel, _) = watch::channel(false);
    Kit { _dir: dir, root, folder, db, settings, mailbox, book, leases, manager, tools, cancel }
}

impl Kit {
    fn cx(&self, agent: Option<&AgentId>, role: Role) -> ToolCx {
        ToolCx {
            session: if agent.is_some() { SessionId("c1".into()) } else { s1() },
            turn: 1,
            call: CallId("call-1".into()),
            role,
            agent: agent.cloned(),
            root: self.root.clone(),
            folder: self.folder.clone(),
            db: self.db.clone(),
            settings: self.settings.clone(),
            index: None,
            write_set: agent.map(|_| Arc::new(WriteSet { entries: vec!["src/".into()] })),
            cancel: self.cancel.subscribe(),
            harness: teff_core::config::HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    /// A registered worker with the lease on `src/`, and its call context.
    fn worker(&self, id: &str) -> (AgentId, ToolCx) {
        let agent = AgentId(id.into());
        let req = SpawnRequest {
            role: SubRole::Worker,
            task: Some("t1".into()),
            goal: "Rename the helper in src".into(),
            context: Vec::new(),
            write_set: vec!["src/".into()],
            checks: Vec::new(),
            commands: Vec::new(),
            agent: None,
        };
        self.book.register(Contract::from_request(&agent, &s1(), &req, &["message".to_string()]));
        assert!(self.leases.try_acquire(&agent, &WriteSet { entries: vec!["src/".into()] }));
        let cx = self.cx(Some(&agent), Role::Worker);
        (agent, cx)
    }

    fn agent_tool(&self) -> Arc<dyn Tool> {
        self.tools.tools(&AgentInfo { role: Role::Worker, depth: 1, writes: true, mcp: vec![], skills: None }).pop().unwrap()
    }

    fn orch_tool(&self) -> Arc<dyn Tool> {
        self.tools.tools(&AgentInfo { role: Role::Orchestrator, depth: 0, writes: true, mcp: vec![], skills: None }).pop().unwrap()
    }

    /// The orchestrator answers message `id`.
    async fn answer(&self, id: i64, decision: &str, text: &str) -> ToolOutput {
        let cx = self.cx(None, Role::Orchestrator);
        self.orch_tool().call(json!({"id": id, "decision": decision, "text": text}), &cx).await
    }

    fn rows(&self) -> Vec<Message> {
        let mut rows = self.mailbox.recent(&s1(), 100);
        rows.reverse();
        rows
    }
}

/// Runs the agent-side tool on its own task so a test can answer what it opens.
fn start(tool: Arc<dyn Tool>, cx: ToolCx, input: Value) -> tokio::task::JoinHandle<ToolOutput> {
    tokio::spawn(async move { tool.call(input, &cx).await })
}

async fn open_row(mail: &Mailbox) -> Message {
    for _ in 0..500 {
        if let Some(m) = mail.open(&s1()).into_iter().next() {
            return m;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no message was opened");
}

async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the call did not end").unwrap()
}

#[tokio::test]
async fn the_provider_gives_each_depth_its_own_side_and_the_answering_side_refuses_a_subagent() {
    let k = kit(30, 12, true);
    let tools = |role, depth| k.tools.tools(&AgentInfo { role, depth, writes: true, mcp: vec![], skills: None });

    for role in [Role::Worker, Role::Implementor, Role::Reviewer] {
        let got = tools(role, 1);
        assert_eq!(got.len(), 1, "{role:?}");
        assert_eq!(got[0].def().name, "message");
        let props = &got[0].def().schema["properties"];
        assert!(props.get("subject").is_some() && props.get("paths").is_some() && props.get("decision").is_none(), "{props}");
    }
    let orch = tools(Role::Orchestrator, 0);
    assert_eq!(orch.len(), 1);
    assert_eq!(orch[0].def().name, "message");
    let props = &orch[0].def().schema["properties"];
    assert!(props.get("decision").is_some() && props.get("wait").is_some() && props.get("subject").is_none(), "{props}");
    assert!(tools(Role::Utility, 0).is_empty() && tools(Role::Worker, 0).is_empty() && tools(Role::Orchestrator, 1).len() == 1);

    let (agent, _) = k.worker("worker-1");
    let id = k
        .mailbox
        .post(NewMessage {
            session: s1(),
            from: agent.clone(),
            to: Addr::Orchestrator,
            kind: MessageKind::Question,
            task: None,
            subject: "q".into(),
            body: String::new(),
            detail: None,
            blocking: true,
        })
        .unwrap();
    let as_agent = k.cx(Some(&agent), Role::Worker);
    let out = orch[0].call(json!({"id": id, "decision": "answer", "text": "yes"}), &as_agent).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert_eq!(k.mailbox.get(id).unwrap().status, MessageStatus::Open, "a subagent session answered nothing");
}

#[tokio::test]
async fn an_agent_cannot_answer_and_a_forged_sender_is_ignored() {
    let k = kit(0, 12, true);
    let (agent, cx) = k.worker("worker-1");
    let id = k
        .mailbox
        .post(NewMessage {
            session: s1(),
            from: AgentId("worker-2".into()),
            to: Addr::Orchestrator,
            kind: MessageKind::Question,
            task: None,
            subject: "other agent's question".into(),
            body: String::new(),
            detail: None,
            blocking: true,
        })
        .unwrap();
    let tool = k.agent_tool();
    let forged = json!({
        "kind": "question", "subject": "mine", "from": "worker-9", "agent": "worker-9", "session": "other",
        "id": id, "decision": "answer", "text": "yes"
    });
    let out = tool.call(forged, &cx).await;
    assert_eq!(out.status, ToolStatus::Ok, "{out:?}");
    assert_eq!(k.mailbox.get(id).unwrap().status, MessageStatus::Open, "no call shape of the agent side answers a message");

    let mine = k.rows().into_iter().find(|m| m.subject == "mine").unwrap();
    assert_eq!((mine.from.clone(), mine.session.clone()), (agent, s1()));
    assert_eq!(mine.to, Addr::Orchestrator);

    for bad in [json!({"id": id, "decision": "approve"}), json!({"kind": "answer", "subject": "x"}), json!({"kind": "redirect", "subject": "x"})] {
        assert_eq!(tool.call(bad, &cx).await.status, ToolStatus::Failed);
    }
    assert_eq!(k.mailbox.get(id).unwrap().status, MessageStatus::Open);
}

#[tokio::test]
async fn a_question_round_trip_returns_the_orchestrators_text() {
    let k = kit(30, 12, true);
    let (agent, cx) = k.worker("worker-1");
    let call = start(k.agent_tool(), cx, json!({"kind": "question", "subject": "which db?", "body": "sqlite or postgres"}));
    let row = open_row(&k.mailbox).await;
    assert_eq!((row.kind, row.blocking, row.from.clone()), (MessageKind::Question, true, agent));
    assert_eq!(row.task.as_ref().map(|t| t.0.as_str()), Some("t1"));

    let said = k.answer(row.id, "answer", "postgres").await;
    assert_eq!(said.status, ToolStatus::Ok, "{said:?}");
    let out = joined(call).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, "answer from orchestrator: postgres");
    let row = k.mailbox.get(row.id).unwrap();
    assert_eq!((row.status, row.decided_by, row.decision), (MessageStatus::Answered, Some(DecidedBy::Orchestrator), Some(Decision::Answer)));
}

#[tokio::test]
async fn silence_applies_the_default_and_no_default_approves() {
    let k = kit(1, 12, true);
    let (_, cx) = k.worker("worker-1");
    let tool = k.agent_tool();
    let (question, override_, deviation) = tokio::join!(
        tool.call(json!({"kind": "question", "subject": "which db?"}), &cx),
        tool.call(json!({"kind": "needs_override", "subject": "may I push?"}), &cx),
        tool.call(json!({"kind": "deviation", "subject": "edit docs", "paths": ["docs/a.md"]}), &cx),
    );
    assert!(question.content.starts_with("no answer within 1s: no answer in time; continue with your best judgement"), "{question:?}");
    assert!(override_.content.starts_with("denied: no override given; do not attempt the action"), "{override_:?}");
    assert!(deviation.content.starts_with("denied: "), "{deviation:?}");
    assert!(![&question, &override_, &deviation].iter().any(|o| o.content.contains("approved")));

    let rows = k.rows();
    assert_eq!(rows.len(), 3);
    for m in &rows {
        assert_eq!((m.status, m.default_applied, m.decided_by), (MessageStatus::Expired, true, Some(DecidedBy::Default)), "{m:?}");
    }
    for m in rows.iter().filter(|m| m.kind != MessageKind::Question) {
        assert_eq!(m.decision, Some(Decision::Deny));
    }
}

#[tokio::test]
async fn a_deviation_appeal_is_approved_adjusted_or_denied_and_extends_the_lease_on_approval() {
    let k = kit(30, 12, true);
    let (agent, cx) = k.worker("worker-1");
    let tool = k.agent_tool();

    let call = start(tool.clone(), cx.clone(), json!({"kind": "deviation", "subject": "edit docs", "paths": ["docs/a.md", "../elsewhere.md"]}));
    let row = open_row(&k.mailbox).await;
    assert_eq!(row.kind, MessageKind::Deviation);
    assert!(k.answer(row.id, "approve", "").await.status == ToolStatus::Ok);
    let out = joined(call).await;
    assert_eq!(out.content, "approved; granted: docs/a.md; ignored: <outside>");
    assert_eq!(k.book.get(&agent).unwrap().grants, ["docs/a.md"]);
    assert!(k.leases.holds(Some(&agent), "docs/a.md"), "the lease was extended");

    let call = start(tool.clone(), cx.clone(), json!({"kind": "deviation", "subject": "edit b"}));
    let row = open_row(&k.mailbox).await;
    assert!(k.answer(row.id, "adjust", "use c.md instead").await.status == ToolStatus::Ok);
    assert_eq!(joined(call).await.content, "adjusted: use c.md instead");

    let call = start(tool.clone(), cx.clone(), json!({"kind": "deviation", "subject": "edit d", "paths": ["docs/d.md"]}));
    let row = open_row(&k.mailbox).await;
    assert!(k.answer(row.id, "deny", "not part of the task").await.status == ToolStatus::Ok);
    let out = joined(call).await;
    assert!(out.content.starts_with("denied: ") && out.content.contains("not part of the task"), "{out:?}");
    assert_eq!(k.book.get(&agent).unwrap().grants, ["docs/a.md"], "a denial grants nothing");
    assert!(!k.leases.holds(Some(&agent), "docs/d.md"), "a denial leaves the lease as it was");
}

#[tokio::test]
async fn without_a_deviation_gate_the_appeal_is_posted_as_a_question() {
    let k = kit(30, 12, true);
    let (_, cx) = k.worker("worker-1");
    let bare = MessageTools::new(k.mailbox.clone(), k.manager.clone()).with_book(k.book.clone());
    let tool = bare.tools(&AgentInfo { role: Role::Worker, depth: 1, writes: true, mcp: vec![], skills: None }).pop().unwrap();
    let call = start(tool, cx, json!({"kind": "deviation", "subject": "edit docs", "paths": ["docs/a.md"]}));
    let row = open_row(&k.mailbox).await;
    assert_eq!(row.kind, MessageKind::Question);
    assert!(k.answer(row.id, "answer", "go ahead").await.status == ToolStatus::Ok);
    assert_eq!(joined(call).await.content, "answer from orchestrator: go ahead");
}

#[tokio::test]
async fn progress_is_stored_without_waiting_once_per_window_and_the_cap_counts_every_kind() {
    let k = kit(0, 12, true);
    let (_, cx) = k.worker("worker-1");
    let tool = k.agent_tool();

    let first = tool.call(json!({"kind": "progress", "subject": "half way"}), &cx).await;
    assert_eq!(first.content, "noted");
    let second = tool.call(json!({"kind": "progress", "subject": "still half way"}), &cx).await;
    assert_eq!(second.content, "skipped (too frequent)");
    let progress: Vec<Message> = k.rows().into_iter().filter(|m| m.kind == MessageKind::Progress).collect();
    assert_eq!(progress.len(), 1);
    assert!(!progress[0].blocking && progress[0].status == MessageStatus::Open && progress[0].subject == "half way");

    for n in 0..11 {
        let out = tool.call(json!({"kind": "question", "subject": format!("q{n}")}), &cx).await;
        assert_eq!(out.status, ToolStatus::Ok, "{out:?}");
    }
    assert_eq!(k.rows().len(), 12);
    let refused = tool.call(json!({"kind": "question", "subject": "one too many"}), &cx).await;
    assert_eq!(refused.status, ToolStatus::Failed);
    assert!(refused.content.contains("12"), "the cap is in the text: {refused:?}");
    assert_eq!(k.rows().len(), 12);
}

#[tokio::test]
async fn a_blocking_message_defaults_at_once_without_a_responder_and_waits_while_one_waits() {
    let k = kit(30, 12, false);
    let (_, cx) = k.worker("worker-1");
    let tool = k.agent_tool();

    let started = std::time::Instant::now();
    let out = tool.call(json!({"kind": "question", "subject": "anyone there?"}), &cx).await;
    assert!(started.elapsed() < Duration::from_secs(5), "no responder: no wait");
    assert_eq!(out.content, HEADLESS, "{out:?}");
    assert!(k.rows()[0].default_applied);

    let waiting = k.manager.waiter(&s1());
    let call = start(tool.clone(), cx.clone(), json!({"kind": "question", "subject": "now?"}));
    let row = open_row(&k.mailbox).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!call.is_finished(), "a waiting orchestrator call is a responder");
    assert_eq!(k.mailbox.get(row.id).unwrap().status, MessageStatus::Open);
    k.answer(row.id, "answer", "yes now").await;
    assert_eq!(joined(call).await.content, "answer from orchestrator: yes now");
    drop(waiting);
    assert!(!k.manager.has_waiter(&s1()));

    let out = tool.call(json!({"kind": "question", "subject": "and now?"}), &cx).await;
    assert_eq!(out.content, HEADLESS, "the guard is released: {out:?}");
}

const HEADLESS: &str = "no one can answer in a headless run; finish what you can and say what you could not do in your summary";

#[tokio::test]
async fn a_message_needs_no_approval_headless() {
    let k = kit(30, 12, false);
    let (_, cx) = k.worker("worker-1");
    let tool = k.agent_tool();
    let h = policy_common::Harness::new();
    for kind in ["question", "deviation", "progress", "needs_override"] {
        let input = json!({"kind": kind, "subject": "s"});
        let actions = tool.actions(&input, &cx).unwrap();
        for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
            let v = policy_common::check(&h.policy, mode, &actions, "message", &h.root, &input).await;
            assert!(policy_common::is_allow(&v), "{kind} in {mode:?}: {v:?}");
        }
    }
}

#[tokio::test]
async fn a_headless_ask_answers_at_once() {
    let k = kit(30, 12, false);
    let (_, cx) = k.worker("worker-1");
    let tool = k.agent_tool();

    let started = std::time::Instant::now();
    let asked = tool.call(json!({"kind": "question", "subject": "anyone?"}), &cx).await;
    assert!(started.elapsed() < Duration::from_secs(5), "headless: no wait for message_timeout_s");
    assert_eq!(asked.content, HEADLESS, "{asked:?}");
    assert!(!asked.content.contains("no answer within"), "{asked:?}");

    let blocked = tool.call(json!({"kind": "needs_override", "subject": "rule blocks me"}), &cx).await;
    assert_eq!(blocked.content, format!("denied: {HEADLESS}"), "{blocked:?}");
    assert!(k.rows().iter().all(|m| m.default_applied), "{:?}", k.rows());
}

#[tokio::test]
async fn an_interactive_ask_still_waits() {
    let k = kit(30, 12, true);
    let (_, cx) = k.worker("worker-1");
    let call = start(k.agent_tool(), cx, json!({"kind": "question", "subject": "which db?"}));
    let row = open_row(&k.mailbox).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!call.is_finished(), "an approver is there: the ask waits");
    assert_eq!(k.mailbox.get(row.id).unwrap().status, MessageStatus::Open);
    k.answer(row.id, "answer", "postgres").await;
    let out = joined(call).await;
    assert_eq!(out.content, "answer from orchestrator: postgres", "{out:?}");
    assert!(!out.content.contains("headless"), "{out:?}");
}

#[tokio::test]
async fn a_read_deny_rule_does_not_block_a_message() {
    use teff_core::permission::Verdict;
    use teff_core::protocol::PermissionMode;
    let k = kit(0, 12, true);
    let (_, cx) = k.worker("worker-1");
    let actions = k
        .agent_tool()
        .actions(&json!({"kind": "question", "subject": "which db?"}), &cx)
        .map_err(|_| "actions refused")
        .unwrap();
    let mut h = policy_common::Harness::new();
    h.policy.set_lists(&["read(*)"], &["read(*)"], &[]);
    for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        let v = tokio::time::timeout(
            Duration::from_secs(10),
            policy_common::check(&h.policy, mode, &actions, "message", &h.root, &policy_common::input()),
        )
        .await
        .expect("the check ended");
        assert!(matches!(v, Verdict::Allow { .. }), "{mode:?}: {v:?}");
    }
}
