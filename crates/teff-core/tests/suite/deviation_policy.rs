//! Deviation policy (21/03): the reason rule, unapproved counting, stop and kill, per-agent override, the main agent's user ask.

use crate::config_common;
use crate::loop_common;
use crate::subagents_kit as kit;

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, prompt, started, until};
use serde_json::json;
use teff_core::config::AgentsCfg;
use teff_core::config::schema::Enforce;
use teff_core::contract::{Contract, ContractBook, DeviationGate, DeviationOverride, DeviationPolicy, OnUnapproved, Outcome, UserAsk};
use teff_core::exec::owners;
use teff_core::mailbox::{Mailbox, Message};
use teff_core::protocol::{AgentId, CallId, DecidedBy, Decision, Event, MessageKind, Role, SessionId};
use teff_core::session::{Approvals, prepare_in};
use teff_core::subagents::{AgentState, Leases, Manager, SpawnRequest, SubRole};
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::tool::{Action, ActionKind, ToolCx, WriteSet};
use teff_gate::ask::Asker;
use teff_store::Db;
use tokio::process::Command;
use tokio::sync::watch;

// ---------------------------------------------------------------------------------------
// The gate over a real store, mailbox and leases

struct Kit {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    folder: std::path::PathBuf,
    db: Arc<Db>,
    settings: Arc<teff_core::config::Settings>,
    mailbox: Mailbox,
    book: Arc<ContractBook>,
    leases: Arc<Leases>,
    gate: Arc<DeviationGate>,
    cancel: watch::Sender<bool>,
}

fn s1() -> SessionId {
    SessionId("s1".into())
}

/// A gate with no judge. `timeout_s` 0 settles every ask at once with the default (a refusal).
fn kit(timeout_s: u32) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let home = teff_core::testing::test_home(&project);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[plan]\nenforce=false\n").unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(&home), &project).unwrap();
    let cfg = AgentsCfg { message_timeout_s: timeout_s, max_deviations_per_agent: 50, ..AgentsCfg::default() };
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
    mailbox.set_interactive(true);
    let book = Arc::new(ContractBook::new(db.clone()));
    let leases = Arc::new(Leases::new());
    let asker = Asker::new(Arc::new(|s: &str| s.split_whitespace().count()), None);
    let gate = Arc::new(DeviationGate::new(Arc::new(asker), mailbox.clone(), book.clone(), settings.clone(), leases.clone()));
    let (cancel, _) = watch::channel(false);
    Kit { _dir: dir, root, folder, db, settings, mailbox, book, leases, gate, cancel }
}

impl Kit {
    /// Registers a worker that may write `src/` and use `write` and `shell`, under `policy` when given.
    fn worker(&self, id: &str, policy: Option<DeviationPolicy>) -> (AgentId, ToolCx) {
        let agent = AgentId(id.into());
        let req = SpawnRequest {
            role: SubRole::Worker,
            task: Some("t1".into()),
            goal: "Rename the helper in src".into(),
            context: Vec::new(),
            write_set: vec!["src/".into()],
            checks: vec!["cargo test -p core".into()],
            commands: Vec::new(),
            agent: None,
        };
        let tools: Vec<String> = ["write", "shell"].map(String::from).to_vec();
        let mut contract = Contract::from_request(&agent, &s1(), &req, &tools);
        contract.deviation = policy;
        self.book.register(contract);
        assert!(self.leases.try_acquire(&agent, &WriteSet { entries: req.write_set.clone() }));
        let cx = self.cx(Some(&agent));
        (agent, cx)
    }

    fn cx(&self, agent: Option<&AgentId>) -> ToolCx {
        ToolCx {
            session: SessionId("c1".into()),
            turn: 1,
            call: CallId("call-1".into()),
            role: Role::Worker,
            agent: agent.cloned(),
            root: self.root.clone(),
            folder: self.folder.clone(),
            db: self.db.clone(),
            settings: self.settings.clone(),
            index: None,
            write_set: Some(Arc::new(WriteSet { entries: vec!["src/".into()] })),
            cancel: self.cancel.subscribe(),
            harness: teff_core::config::HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    /// A shell command outside the contract, with the reason the agent gave.
    async fn run(&self, cx: &ToolCx, command: &str, said: Option<&str>) -> Outcome {
        let actions = [shell(command)];
        let call = self.gate.on_call(cx, "shell", &actions, said);
        tokio::time::timeout(Duration::from_secs(10), call).await.expect("the gate answered in time").expect("the agent has a contract")
    }

    fn rows(&self) -> Vec<Message> {
        let mut rows = self.mailbox.recent(&s1(), 100);
        rows.reverse();
        rows
    }
}

fn shell(command: &str) -> Action {
    let mut action = Action::new(ActionKind::Shell, format!("shell: {command}"));
    action.command = Some(command.to_string());
    action
}

fn policy(require_reason: Enforce, on_unapproved: OnUnapproved, stop_after: u32) -> DeviationPolicy {
    DeviationPolicy { require_reason, on_unapproved, stop_after, main_contract: false }
}

fn refusal(out: Outcome) -> String {
    match out {
        Outcome::Refuse { reason } => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn an_override_replaces_only_the_keys_it_sets() {
    let base = DeviationPolicy::default();
    assert_eq!(DeviationOverride::default().apply(&base), base, "an empty override changes nothing");
    let over = DeviationOverride { stop_after: Some(1), on_unapproved: Some(OnUnapproved::Kill), ..DeviationOverride::default() };
    let got = over.apply(&policy(Enforce::Block, OnUnapproved::Refuse, 9));
    assert_eq!(got, policy(Enforce::Block, OnUnapproved::Kill, 1));
    assert_eq!(base.resolved(Some(&over)), policy(Enforce::Warn, OnUnapproved::Kill, 1));
    assert_eq!(base.resolved(None), base);
    assert_eq!(DeviationPolicy::default(), policy(Enforce::Warn, OnUnapproved::Refuse, 3), "the v0.1 behaviour");
}

#[tokio::test]
async fn block_refuses_a_deviation_with_no_or_a_short_reason_before_anything_else() {
    let k = kit(0);
    let (agent, cx) = k.worker("worker-1", Some(policy(Enforce::Block, OnUnapproved::Refuse, 3)));
    for said in [None, Some(""), Some("short"), Some("          ")] {
        let text = refusal(k.run(&cx, "make deploy", said).await);
        assert!(text.starts_with("deviation refused: give a reason"), "{said:?}: {text}");
    }
    assert!(k.rows().is_empty(), "nobody was asked: the rule comes before the refused list, budget and judge");
    assert_eq!(k.book.bump_deviations(&agent), 1, "the budget was not touched");
    let notes = k.book.unapproved(&agent);
    assert_eq!(notes.len(), 4, "each one counts as unapproved");
    assert!(notes.iter().all(|n| n.no_reason));
}

#[tokio::test]
async fn block_lets_a_reason_of_ten_characters_through_to_the_ask() {
    let k = kit(0);
    let (_, cx) = k.worker("worker-1", Some(policy(Enforce::Block, OnUnapproved::Refuse, 3)));
    let text = refusal(k.run(&cx, "make deploy", Some("the deploy script is the only way to build")).await);
    assert_eq!(text, "no decision in time; next: do the part your write set allows and say what you could not do", "asked, and the zero timeout refused it");
    let rows = k.rows();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].body.contains("agent said (untrusted): the deploy script"), "{}", rows[0].body);
}

#[tokio::test]
async fn warn_lets_a_reason_less_deviation_proceed_and_marks_its_row() {
    for level in [Enforce::Warn, Enforce::Off] {
        let k = kit(0);
        let (_, cx) = k.worker("worker-1", Some(policy(level, OnUnapproved::Refuse, 3)));
        let text = refusal(k.run(&cx, "make deploy", None).await);
        assert_eq!(text, "no decision in time; next: do the part your write set allows and say what you could not do", "{level:?}: not refused for the missing reason");
        let rows = k.rows();
        assert_eq!(rows.len(), 1, "{level:?}: the orchestrator was asked");
        let detail: serde_json::Value = serde_json::from_str(rows[0].detail.as_deref().unwrap()).unwrap();
        assert_eq!(detail["has_reason"], json!(false), "{level:?}: the audit can list it");
    }
}

#[tokio::test]
async fn the_orchestrator_policy_applies_when_the_contract_carries_none() {
    let mut k = kit(0);
    let mut settings = (*k.settings).clone();
    settings.workflow.agent_entries.insert("orchestrator".into(), json!({"deviation": {"require_reason": "block"}}));
    k.settings = Arc::new(settings);
    k.gate = Arc::new(DeviationGate::new(
        Arc::new(Asker::new(Arc::new(|s: &str| s.split_whitespace().count()), None)),
        k.mailbox.clone(),
        k.book.clone(),
        k.settings.clone(),
        k.leases.clone(),
    ));
    let (_, cx) = k.worker("worker-1", None);
    assert!(refusal(k.run(&cx, "make deploy", None).await).starts_with("deviation refused: give a reason"));
}

#[tokio::test]
async fn refuse_never_stops_however_many_deviations_are_refused() {
    let k = kit(0);
    let (agent, cx) = k.worker("worker-1", Some(policy(Enforce::Warn, OnUnapproved::Refuse, 1)));
    for i in 0..5 {
        let text = refusal(k.run(&cx, &format!("make step-{i}"), Some("a reason that is long enough")).await);
        assert_eq!(text, "no decision in time; next: do the part your write set allows and say what you could not do");
    }
    assert_eq!(k.book.unapproved(&agent).len(), 5);
    assert_eq!(k.book.halted(&agent), None, "refuse keeps the v0.1 behaviour");
    assert!(k.rows().iter().all(|m| m.kind != MessageKind::Stop));
}

#[tokio::test]
async fn stop_after_n_unapproved_deviations_sets_a_stop_verdict_and_posts_a_notice() {
    let k = kit(0);
    let (agent, cx) = k.worker("worker-1", Some(policy(Enforce::Warn, OnUnapproved::Stop, 2)));
    let first = refusal(k.run(&cx, "make one", Some("a reason that is long enough")).await);
    assert_eq!(first, "no decision in time; next: do the part your write set allows and say what you could not do");
    assert_eq!(k.book.halted(&agent), None, "one is below stop_after");
    let second = refusal(k.run(&cx, "make two", Some("a reason that is long enough")).await);
    assert!(second.starts_with("stopped: 2 unapproved deviations"), "{second}");
    let halt = k.book.halted(&agent).expect("a verdict");
    assert!(!halt.kill);
    assert!(halt.why.contains("run make one") && halt.why.contains("run make two"), "{}", halt.why);
    let notices: Vec<Message> = k.rows().into_iter().filter(|m| m.kind == MessageKind::Stop).collect();
    assert_eq!(notices.len(), 1, "one notice to the orchestrator");
    assert!(!notices[0].blocking && notices[0].subject.contains("stopped"), "{:?}", notices[0]);
}

#[tokio::test]
async fn the_main_agent_policy_is_the_orchestrator_entry_over_the_built_in_one() {
    let k = kit(0);
    let mut s = (*k.settings).clone();
    assert_eq!(teff_core::contract::main_policy(&s), DeviationPolicy::default(), "no entry, the built-in policy");
    s.workflow.agent_entries.insert("orchestrator".into(), json!({"deviation": {"on_unapproved": "stop", "stop_after": 1, "main_contract": true}}));
    let got = teff_core::contract::main_policy(&s);
    assert_eq!(got, DeviationPolicy { require_reason: Enforce::Warn, on_unapproved: OnUnapproved::Stop, stop_after: 1, main_contract: true });
}

#[tokio::test]
async fn clearing_a_halt_starts_the_unapproved_count_again() {
    let k = kit(0);
    let (agent, cx) = k.worker("worker-1", Some(policy(Enforce::Warn, OnUnapproved::Stop, 2)));
    k.run(&cx, "make one", Some("a reason that is long enough")).await;
    k.run(&cx, "make two", Some("a reason that is long enough")).await;
    assert!(k.book.halted(&agent).is_some());
    k.book.clear_halt(&agent);
    assert_eq!(k.book.halted(&agent), None);
    assert!(k.book.unapproved(&agent).is_empty(), "the count restarts with the halt cleared");
    let third = refusal(k.run(&cx, "make three", Some("a reason that is long enough")).await);
    assert_eq!(third, "no decision in time; next: do the part your write set allows and say what you could not do", "one new refusal is below stop_after");
    assert_eq!(k.book.halted(&agent), None);
    let fourth = refusal(k.run(&cx, "make four", Some("a reason that is long enough")).await);
    assert!(fourth.starts_with("stopped: 2 unapproved deviations"), "{fourth}");
    let notices = k.rows().into_iter().filter(|m| m.kind == MessageKind::Stop).count();
    assert_eq!(notices, 2, "the orchestrator hears of the second stop too");
}

#[tokio::test]
async fn kill_after_n_unapproved_deviations_sets_a_kill_verdict() {
    let k = kit(0);
    let (agent, cx) = k.worker("worker-1", Some(policy(Enforce::Block, OnUnapproved::Kill, 1)));
    let text = refusal(k.run(&cx, "make deploy", None).await);
    assert!(text.starts_with("killed: 1 unapproved deviations"), "{text}");
    assert!(text.contains("deviation refused: give a reason"), "the last refusal is named: {text}");
    let halt = k.book.halted(&agent).expect("a verdict");
    assert!(halt.kill);
    assert_eq!(halt.summary(), format!("killed: {}", halt.why));
    let notices: Vec<Message> = k.rows().into_iter().filter(|m| m.kind == MessageKind::Stop).collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].subject.contains("killed"), "{}", notices[0].subject);
}

#[tokio::test]
async fn approvals_never_count_toward_stop_after() {
    let k = kit(30);
    let (agent, cx) = k.worker("worker-1", Some(policy(Enforce::Warn, OnUnapproved::Stop, 1)));
    for i in 0..3 {
        let (gate, cx2) = (k.gate.clone(), k.cx(Some(&agent)));
        let command = format!("make step-{i}");
        let task = tokio::spawn(async move { gate.on_call(&cx2, "shell", &[shell(&command)], Some("a reason that is long enough")).await });
        let row = open_row(&k.mailbox).await;
        k.mailbox.answer(row.id, Decision::Approve, "", DecidedBy::Orchestrator).unwrap();
        let out = tokio::time::timeout(Duration::from_secs(10), task).await.expect("answered").unwrap();
        assert_eq!(out, Some(Outcome::Allow { by: DecidedBy::Orchestrator }));
    }
    drop(cx);
    assert!(k.book.unapproved(&agent).is_empty(), "three approvals, none counted");
    assert_eq!(k.book.halted(&agent), None);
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

// ---------------------------------------------------------------------------------------
// The main agent asks the user

struct Fixed(Result<(), String>, Mutex<Vec<String>>);

impl UserAsk for Fixed {
    fn ask<'a>(&'a self, action: String, _why: String) -> BoxFuture<'a, Result<(), String>> {
        self.1.lock().unwrap().push(action);
        Box::pin(async move { self.0.clone() })
    }
}

fn main_contract(k: &Kit, p: DeviationPolicy) -> (AgentId, ToolCx) {
    let id = AgentId("orchestrator-main".into());
    k.book.register(Contract {
        agent: id.clone(),
        session: s1(),
        task: Some("T1".into()),
        intent: "docs task".into(),
        write_set: vec!["docs/".into()],
        tools: vec!["write".into(), "shell".into()],
        acceptance: vec!["cargo test".into()],
        grants: Vec::new(),
        resolved: None,
        deviation: Some(p),
    });
    let cx = k.cx(Some(&id));
    (id, cx)
}

#[tokio::test]
async fn the_main_agent_asks_the_user_and_headless_it_is_denied() {
    let k = kit(0);
    let (id, cx) = main_contract(&k, policy(Enforce::Warn, OnUnapproved::Refuse, 3));
    let command = [shell("make deploy")];

    let yes = Fixed(Ok(()), Mutex::default());
    let out = k.gate.on_call_by_user(&cx, "shell", &command, Some("a reason that is long enough"), &yes).await;
    assert_eq!(out, Some(Outcome::Allow { by: DecidedBy::User }));
    assert_eq!(yes.1.lock().unwrap().as_slice(), ["run make deploy"]);
    assert!(k.rows().is_empty(), "the orchestrator mailbox is not used for the main agent");
    assert!(k.book.unapproved(&id).is_empty());

    let headless = Fixed(Err("no one to approve (headless)".into()), Mutex::default());
    let out = k.gate.on_call_by_user(&cx, "shell", &[shell("make other")], Some("a reason that is long enough"), &headless).await;
    assert_eq!(out, Some(Outcome::Refuse { reason: "no one to approve (headless)".into() }));
    assert_eq!(k.book.unapproved(&id).len(), 1, "a denial counts like any other refusal");
}

#[tokio::test]
async fn only_an_explicit_user_deny_is_remembered_and_a_new_plan_starts_clean() {
    let k = kit(0);
    let (id, cx) = main_contract(&k, policy(Enforce::Warn, OnUnapproved::Refuse, 3));
    let said = Some("a reason that is long enough");

    // Cancelled and headless refuse that one attempt; the next attempt asks again.
    for reason in ["cancelled", "no one to approve (headless)"] {
        let ask = Fixed(Err(reason.into()), Mutex::default());
        for _ in 0..2 {
            let out = k.gate.on_call_by_user(&cx, "shell", &[shell("make once")], said, &ask).await;
            assert_eq!(out, Some(Outcome::Refuse { reason: reason.into() }), "{reason}");
        }
        assert_eq!(ask.1.lock().unwrap().len(), 2, "{reason}: asked both times");
    }

    // An explicit deny is kept: the same deviation is refused without asking again.
    k.book.begin_plan(&id, "plan one");
    let deny = Fixed(Err("denied by the user".into()), Mutex::default());
    let first = k.gate.on_call_by_user(&cx, "shell", &[shell("make deploy")], said, &deny).await;
    assert_eq!(first, Some(Outcome::Refuse { reason: "denied by the user".into() }));
    let second = refusal(k.gate.on_call_by_user(&cx, "shell", &[shell("make deploy")], said, &deny).await.unwrap());
    assert!(second.starts_with("already refused: denied by the user"), "{second}");
    assert_eq!(deny.1.lock().unwrap().len(), 1);

    // The same plan keeps its counts; a new plan forgets them.
    k.book.begin_plan(&id, "plan one");
    let again = refusal(k.gate.on_call_by_user(&cx, "shell", &[shell("make deploy")], said, &deny).await.unwrap());
    assert!(again.starts_with("already refused"), "{again}");
    k.book.begin_plan(&id, "plan two");
    assert!(k.book.unapproved(&id).is_empty());
    let fresh = k.gate.on_call_by_user(&cx, "shell", &[shell("make deploy")], said, &deny).await;
    assert_eq!(fresh, Some(Outcome::Refuse { reason: "denied by the user".into() }), "asked again in the new plan");
    assert_eq!(deny.1.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_main_agent_obeys_the_reason_and_stop_rules_with_kill_ending_the_turn() {
    let k = kit(0);
    let (id, cx) = main_contract(&k, policy(Enforce::Block, OnUnapproved::Kill, 1));
    let user = Fixed(Ok(()), Mutex::default());
    let out = k.gate.on_call_by_user(&cx, "shell", &[shell("make deploy")], None, &user).await;
    let text = refusal(out.expect("the main agent has a contract"));
    assert!(text.starts_with("killed: 1 unapproved deviations"), "{text}");
    assert!(user.1.lock().unwrap().is_empty(), "no reason: the user was not asked");
    assert!(k.book.halted(&id).is_some_and(|h| h.kill));
}

// ---------------------------------------------------------------------------------------
// The agent loop and the manager

fn config(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['spawn(*)','read(*)','search(*)','echo(*)','message(*)']\n",
    )
    .unwrap();
}

type Slot = Arc<Mutex<Option<Arc<Manager>>>>;

fn grab(slot: &Slot) -> impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static {
    let slot = slot.clone();
    move |b| *slot.lock().unwrap() = b.get::<Manager>()
}

fn sleeper() -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 60"]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "sleep 60"]);
        c
    }
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .expect("ps runs");
        let stat = String::from_utf8_lossy(&out.stdout);
        let stat = stat.trim();
        !stat.is_empty() && !stat.starts_with('Z')
    }
}

async fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn killing_a_running_agent_ends_it_failed_as_killed_and_leaves_no_child_process() {
    let env = Env::new();
    config(&env);
    let orch = ScriptedProvider::new(vec![kit::spawn_call("s1", vec![kit::agent("implementor", "hold")]), text_reply("done")]);
    let held = kit::Gated::subagents(ScriptedProvider::new(vec![text_reply(&kit::worker_ret(&[], "never"))]));
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orch.clone()) as _)]),
        (Role::Implementor, vec![("i", Arc::new(held.clone()) as _)]),
    ]);
    let slot = Slot::default();
    let o = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let manager = slot.lock().unwrap().clone().expect("the manager is wired");

    let mut found = None;
    wait_for("the agent to run", Duration::from_secs(15), || {
        found = manager.snapshot().into_iter().find(|r| r.state == AgentState::Running);
        found.is_some()
    })
    .await;
    let row = found.unwrap();
    let child = owners().owner(&row.session.0, Some(row.agent.0.as_str())).unwrap().spawn(sleeper()).expect("a sleeping child");
    let pid = child.id().expect("a pid");
    assert!(alive(pid));

    assert!(manager.kill(&row.agent, "2 unapproved deviations: run a; run b"));
    assert!(!manager.kill(&AgentId("nobody-9".into()), "x"), "an unknown agent is not active");

    let events = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    wait_for("the child to die", Duration::from_secs(15), || !alive(pid)).await;
    let ended = manager.snapshot().into_iter().find(|r| r.agent == row.agent).unwrap();
    assert_eq!(ended.state, AgentState::Failed, "killed is a failed run, no new state");
    assert!(ended.ended_ms.is_some());
    let seen = kit::request_text(orch.requests().last().unwrap());
    assert!(seen.contains("killed: 2 unapproved deviations"), "{seen}");
    assert!(manager.send(&row.agent, "go on".into()).is_err(), "a killed agent takes no follow-up");
    drop(child);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_stop_verdict_ends_the_run_as_a_failed_partial_result_naming_the_deviations() {
    let env = Env::new();
    config(&env);
    let orch = ScriptedProvider::new(vec![kit::spawn_call("s1", vec![kit::agent("implementor", "hold")]), text_reply("done")]);
    let held = kit::Gated::subagents(ScriptedProvider::new(vec![text_reply(&kit::worker_ret(&[], "never"))]));
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orch.clone()) as _)]),
        (Role::Implementor, vec![("i", Arc::new(held.clone()) as _)]),
    ]);
    let slot = Slot::default();
    let o = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let manager = slot.lock().unwrap().clone().expect("the manager is wired");
    let mut found = None;
    wait_for("the agent to run", Duration::from_secs(15), || {
        found = manager.snapshot().into_iter().find(|r| r.state == AgentState::Running);
        found.is_some()
    })
    .await;
    let row = found.unwrap();
    let halt = teff_core::contract::Halt { why: "3 unapproved deviations: run a; run b; run c".into(), kill: false };
    assert!(manager.halt(&row.agent, halt));
    held.release(4);

    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    let ended = manager.snapshot().into_iter().find(|r| r.agent == row.agent).unwrap();
    assert_eq!(ended.state, AgentState::Failed);
    let seen = kit::request_text(orch.requests().last().unwrap());
    assert!(seen.contains("stopped: 3 unapproved deviations: run a; run b; run c"), "{seen}");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_agent_loop_ends_at_the_threshold_with_no_further_model_call() {
    let env = Env::new();
    config(&env);
    let script = ScriptedProvider::new(vec![
        teff_core::testing::tool_reply("", &[("w", "write", json!({"path": "notes.md", "content": "x"}))]),
        text_reply("this reply must never be requested"),
    ]);
    let book_slot: Arc<Mutex<Option<Arc<ContractBook>>>> = Arc::default();
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let held = book_slot.clone();
    let model = script.clone();
    let options = teff_core::session::SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b: &mut teff_core::engine::EngineBuilder| {
            b.models(Arc::new(teff_core::testing::StaticModels::new(Arc::new(model))));
            b.tools(Arc::new(teff_core::testing::EchoTools));
            let book = b.get::<ContractBook>().expect("the contract book is wired");
            *held.lock().unwrap() = Some(book.clone());
            b.pipeline(Arc::new(Confined { book, set: vec!["allowed.txt".into()] }));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "change").await;
    finish(front, handle).await;

    assert_eq!(script.requests().len(), 1, "no model call after the kill verdict");
    let text = events
        .iter()
        .find_map(|e| match e {
            Event::Denied { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .expect("the call was denied");
    assert!(text.starts_with("killed: 1 unapproved deviations"), "{text}");
    assert!(text.contains("deviation refused: give a reason"), "{text}");
    assert!(!env.root.join("notes.md").exists());
    let book = book_slot.lock().unwrap().clone().unwrap();
    assert!(book.halted(&AgentId("T1".into())).is_some_and(|h| h.kill));
}

/// Runs one turn as agent `T1` confined to `allowed.txt`, under a block and kill-at-1 policy.
struct Confined {
    book: Arc<ContractBook>,
    set: Vec<String>,
}

impl teff_core::engine::Pipeline for Confined {
    fn turn<'a>(&'a self, t: &'a mut teff_core::engine::Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), teff_core::engine::EngineError>> {
        Box::pin(async move {
            let info = teff_core::tool::AgentInfo { role: Role::Worker, depth: 1, writes: true, mcp: vec![], skills: None };
            let agent = AgentId("T1".into());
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
            let mut contract = Contract::from_request(&agent, t.session(), &req, &tools);
            contract.deviation = Some(policy(Enforce::Block, OnUnapproved::Kill, 1));
            self.book.register(contract);
            let spec = teff_core::agent::AgentSpec {
                role: info.role,
                info,
                session: t.session().clone(),
                agent: Some(agent),
                write_set: Some(Arc::new(WriteSet { entries: self.set.clone() })),
            };
            let prefix = t.agent().context().prefix().clone();
            t.spawn_agent(spec, prefix).run(prompt, t.io()).await.map(|_| ())
        })
    }
}

// ---------------------------------------------------------------------------------------
// Presets and keys

#[test]
fn the_strict_preset_requires_a_reason_and_kills_at_the_first_unapproved_deviation() {
    let env = config_common::Env::new();
    env.project_toml("preset = \"strict\"\n");
    let (settings, _) = env.try_load_session(&[]).unwrap();
    assert_eq!(teff_core::contract::main_policy(&settings), policy(Enforce::Block, OnUnapproved::Kill, 1));
    for name in ["standard", "solo", "none"] {
        env.project_toml(&format!("preset = \"{name}\"\n"));
        let (settings, _) = env.try_load_session(&[]).unwrap();
        assert_eq!(teff_core::contract::main_policy(&settings), DeviationPolicy::default(), "{name}");
    }
}

#[test]
fn the_deviation_table_reads_from_an_agent_file_and_a_workflow_table_is_refused() {
    let env = config_common::Env::new();
    let table = "require_reason = \"block\"\non_unapproved = \"stop\"\nstop_after = 5\nmain_contract = true\n";
    env.write_home("agents/orchestrator.orchestrator.toml", &format!("[deviation]\n{table}"));
    let (settings, _) = env.try_load_session(&[]).unwrap();
    assert_eq!(
        teff_core::contract::main_policy(&settings),
        DeviationPolicy { require_reason: Enforce::Block, on_unapproved: OnUnapproved::Stop, stop_after: 5, main_contract: true }
    );
    env.project_toml(&format!("[agents.orchestrator.deviation]\n{table}"));
    let message = env.try_load_session(&[]).expect_err("the table was loaded").to_string();
    assert!(message.contains("docs/agents.md"), "{message}");
    assert!(message.contains("/help"), "{message}");
    assert!(!message.contains("agents migrate"), "{message}");
}
