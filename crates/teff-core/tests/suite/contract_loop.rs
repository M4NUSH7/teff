//! The gate in the tool-call path: what it never bypasses, and who it never checks (phase 15 unit 02, acceptance 9 and 11).

use crate::loop_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::json;
use teff_core::agent::AgentSpec;
use teff_core::contract::{Contract, ContractBook, DeviationGate};
use teff_core::engine::{EngineBuilder, EngineError, Pipeline, Turn};
use teff_core::mailbox::Mailbox;
use teff_core::protocol::{AgentId, ApprovalDecision, Event, FrontEnd, Role};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, prepare_in};
use teff_core::subagents::{Leases, Manager, SpawnRequest, SubRole};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_core::tool::{AgentInfo, WriteSet};
use teff_gate::ask::Asker;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Decoded};
use teff_provider::Part;

fn configure(env: &Env, extra: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        format!("[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['read(*)','search(*)','echo(*)']\n{extra}"),
    )
    .unwrap();
}

fn result(script: &ScriptedProvider, id: &str) -> String {
    script
        .requests()
        .iter()
        .flat_map(|r| &r.messages)
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            Part::ToolResult { id: got, content, .. } if got == id => Some(content.clone()),
            _ => None,
        })
        .unwrap()
}

fn messages(env: &Env) -> i64 {
    env.db().read(|c| Ok(c.query_row("SELECT count(*) FROM agent_messages", [], |r| r.get::<_, i64>(0))?)).unwrap()
}

// A remote-shaped tier that answers every question with `verdict` and counts its calls.
struct Remote {
    verdict: bool,
    calls: Arc<AtomicUsize>,
}

impl Judge for Remote {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 6000 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|r| {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(JudgeReply {
                    answers: r
                        .questions
                        .iter()
                        .map(|_| Answer {
                            probabilities: vec![if self.verdict { 0.95 } else { 0.05 }],
                            decoded: Decoded::Noul(self.verdict),
                            checkpoint: "remote-model".into(),
                            cached: false,
                        })
                        .collect(),
                    usage: None,
                    provider: "prov".into(),
                    model: "remote-model".into(),
                    latency_ms: 1,
                })
            })
            .collect()
    }
    fn describe(&self) -> Option<(String, String)> {
        Some(("prov".into(), "remote-model".into()))
    }
}

/// Runs one turn as agent `agent` confined to `set`; with `registered`, under a contract.
struct Confined {
    agent: Option<&'static str>,
    depth: u8,
    set: Vec<String>,
    registered: Option<(Arc<ContractBook>, Arc<Leases>)>,
}

impl Pipeline for Confined {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let info = AgentInfo { role: Role::Worker, depth: self.depth, writes: true, mcp: vec![], skills: None };
            let agent = self.agent.map(|a| AgentId(a.into()));
            if let (Some(agent), Some((book, leases))) = (&agent, &self.registered) {
                let req = SpawnRequest {
                    role: SubRole::Worker,
                    task: Some("t1".into()),
                    goal: "Edit allowed.txt only".into(),
                    context: Vec::new(),
                    write_set: self.set.clone(),
                    checks: Vec::new(),
                    commands: Vec::new(),
                    agent: None,
                };
                let tools: Vec<String> = ["write", "edit", "shell", "read"].map(String::from).to_vec();
                book.register(Contract::from_request(agent, t.session(), &req, &tools));
                assert!(leases.try_acquire(agent, &WriteSet { entries: self.set.clone() }));
            }
            let spec = AgentSpec {
                role: info.role,
                info,
                session: t.session().clone(),
                agent,
                write_set: Some(Arc::new(WriteSet { entries: self.set.clone() })),
            };
            let prefix = t.agent().context().prefix().clone();
            t.spawn_agent(spec, prefix).run(prompt, t.io()).await.map(|_| ())
        })
    }
}

/// What a run installs: the agent id, whether it has a contract, and the remote judge (none: the wired gate stays).
struct Setup {
    agent: Option<&'static str>,
    /// 0 gives the agent the shell tool; 1 is a confined subagent without it.
    depth: u8,
    contract: bool,
    judge: Option<(bool, Arc<AtomicUsize>)>,
}

fn open(env: &Env, script: ScriptedProvider, setup: Setup) -> (FrontEnd, SessionHandle) {
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let settings = Arc::new(prepared.settings.clone());
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b: &mut EngineBuilder| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(EchoTools));
            let book = b.get::<ContractBook>().expect("the contract book is wired");
            let manager = b.get::<Manager>().expect("the manager is wired");
            assert!(b.get::<DeviationGate>().is_some(), "the deviation gate is wired");
            if let Some((verdict, calls)) = setup.judge {
                let asker = Asker::new(Arc::new(|s: &str| s.split_whitespace().count()), None);
                asker.set_remote(Arc::new(Remote { verdict, calls }));
                let mailbox = b.get::<Mailbox>().expect("the mailbox is wired");
                b.put(Arc::new(DeviationGate::new(Arc::new(asker), (*mailbox).clone(), book.clone(), settings, manager.leases())));
            }
            let registered = setup.contract.then(|| (book, manager.leases()));
            b.pipeline(Arc::new(Confined { agent: setup.agent, depth: setup.depth, set: vec!["allowed.txt".into()], registered }));
        })),
        ..Default::default()
    };
    teff_core::session::open(prepared, options).unwrap()
}

#[tokio::test]
async fn the_hard_guard_refuses_git_and_teff_paths_with_no_judge_call() {
    for path in [".git/x", ".teff/sot.toml"] {
        let env = Env::new();
        configure(&env, "");
        let calls = Arc::new(AtomicUsize::new(0));
        let script = ScriptedProvider::new(vec![
            tool_reply("", &[("w", "write", json!({"path": path, "content": "x"}))]),
            text_reply("refused"),
        ]);
        let setup = Setup { agent: Some("T1"), depth: 1, contract: true, judge: Some((true, calls.clone())) };
        let (mut front, handle) = open(&env, script.clone(), setup);
        started(&mut front).await;
        let events = run_turn(&mut front, "change").await;
        finish(front, handle).await;
        let text = result(&script, "w");
        assert!(text.starts_with("denied: ") && text.contains("off limits"), "{path}: {text}");
        assert!(!events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{path}: the judge was not asked");
        assert_eq!(messages(&env), 0, "{path}: nothing was posted");
        assert!(!env.root.join(path).exists());
    }
}

#[tokio::test]
async fn an_approved_deviation_still_asks_for_permission_in_manual_mode() {
    let env = Env::new();
    configure(&env, "");
    let calls = Arc::new(AtomicUsize::new(0));
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w", "write", json!({"path": "notes.md", "content": "hello"}))]),
        text_reply("done"),
    ]);
    let setup = Setup { agent: Some("T1"), depth: 1, contract: true, judge: Some((true, calls.clone())) };
    let (mut front, handle) = open(&env, script.clone(), setup);
    started(&mut front).await;
    prompt(&mut front, "change").await;
    let before = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, .. }) = before.last().cloned() else { panic!("no approval request") };
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the deviation was judged before the permission check");
    assert!(!env.root.join("notes.md").exists(), "nothing is written before the answer");
    approve(&mut front, &request, ApprovalDecision::Deny).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert!(result(&script, "w").starts_with("denied: "), "{}", result(&script, "w"));
    assert!(!env.root.join("notes.md").exists());
    let (status, decision, by): (String, String, String) = env
        .db()
        .read(|c| {
            Ok(c.query_row("SELECT status, decision, decided_by FROM agent_messages", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?)
        })
        .unwrap();
    assert_eq!((status.as_str(), decision.as_str(), by.as_str()), ("answered", "approve", "judge"));
}

#[tokio::test]
async fn a_deny_listed_command_stays_denied_after_an_approved_deviation() {
    let env = Env::new();
    configure(&env, "deny=['shell(rm *)']\n");
    std::fs::write(env.root.join("notes.txt"), "keep").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("s", "shell", json!({"command": "rm notes.txt"}))]),
        text_reply("refused"),
    ]);
    let setup = Setup { agent: Some("T1"), depth: 0, contract: true, judge: Some((true, calls.clone())) };
    let (mut front, handle) = open(&env, script.clone(), setup);
    started(&mut front).await;
    prompt(&mut front, "clean up").await;
    let before = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, reason, .. }) = before.last().cloned() else { panic!("no approval request") };
    assert!(reason.contains("denied by permissions.deny"), "{reason}");
    approve(&mut front, &request, ApprovalDecision::Deny).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the command was out of contract and judged");
    let text = result(&script, "s");
    assert!(text.starts_with("denied: "), "{text}");
    assert_eq!(std::fs::read_to_string(env.root.join("notes.txt")).unwrap(), "keep");
}

#[tokio::test]
async fn an_agent_without_a_contract_behaves_as_before() {
    // The orchestrator's own turn has no agent id; the other agent is simply not registered.
    for agent in [None, Some("T1")] {
        let env = Env::new();
        configure(&env, "");
        let script = ScriptedProvider::new(vec![
            tool_reply("", &[("w", "write", json!({"path": "blocked.txt", "content": "blocked"}))]),
            text_reply("refused"),
        ]);
        let setup = Setup { agent, depth: 1, contract: false, judge: None };
        let (mut front, handle) = open(&env, script.clone(), setup);
        started(&mut front).await;
        let events = run_turn(&mut front, "change").await;
        finish(front, handle).await;
        assert!(!events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })));
        assert!(result(&script, "w").starts_with("gate: outside write_set:"), "{}", result(&script, "w"));
        assert!(!env.root.join("blocked.txt").exists());
        assert_eq!(messages(&env), 0, "{agent:?}: no deviation message");
    }
}
