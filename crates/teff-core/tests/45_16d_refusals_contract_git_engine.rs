//! Every refusal of the contract gate, the git rules, the budget stop and the prompt hook names the allowed next step.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use loop_common::{FnHook, finish, run_turn, started};
use serde_json::json;
use teff_core::config::schema::Enforce;
use teff_core::config::{AgentsCfg, Config, Git as GitCfg, Instructions, Settings, TrustState, Workflow};
use teff_core::contract::{Contract, ContractBook, DeviationGate, Outcome};
use teff_core::engine::{CallGuard, EngineError, Pipeline, Turn, TurnIo};
use teff_core::git::neverprune::{self, Mark};
use teff_core::git::waves::WaveGit;
use teff_core::git::{Git, GitError};
use teff_core::hooks::{HookDecision, HookEvent, HookKind, HookReply};
use teff_core::lifecycle::budget::BudgetGuard;
use teff_core::mailbox::{Mailbox, Message};
use teff_core::models::{Models, Picked};
use teff_core::protocol::{AgentId, CallId, DecidedBy, Decision, Event, Role, SessionId};
use teff_core::session::{Approvals, prepare_in};
use teff_core::subagents::{Leases, SpawnRequest, SubRole};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply};
use teff_core::tool::{ToolCx, WriteSet};
use teff_core::workflow::waves::Wave;
use teff_core::workflow::{GitFlow, RoutedTask, TaskReport, WorkflowState};
use teff_gate::ask::Asker;
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::protocol::{Answer, Decoded};
use teff_store::Db;
use tokio::sync::watch;
use workflow_kit::{configure, done, open, standard};

const NEXT: &str = "; next: ";

fn split<'a>(name: &str, full: &'a str) -> (&'a str, &'a str) {
    full.split_once(NEXT).unwrap_or_else(|| panic!("{name}: no `; next: ` in {full:?}"))
}

fn one_line(name: &str, step: &str) {
    assert!(!step.is_empty() && !step.contains(['\n', '\r']) && step.chars().count() <= 160, "{name}: {step:?}");
}

// ---------------------------------------------------------------------------------------
// The contract gate over a real store, mailbox and leases

fn answer(verdict: Option<bool>) -> Answer {
    match verdict {
        Some(yes) => Answer { probabilities: vec![if yes { 0.95 } else { 0.05 }], decoded: Decoded::Noul(yes), checkpoint: "fixture".into(), cached: false },
        None => Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: "fixture".into(), cached: false },
    }
}

struct Opts {
    verdict: Option<bool>,
    auto_allow: &'static str,
    max_deviations: u32,
    timeout_s: u32,
    block: bool,
}

impl Opts {
    fn new(verdict: Option<bool>) -> Self {
        Opts { verdict, auto_allow: "any", max_deviations: 6, timeout_s: 120, block: false }
    }
}

struct Kit {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    db: Arc<Db>,
    settings: Arc<Settings>,
    mailbox: Mailbox,
    book: Arc<ContractBook>,
    leases: Arc<Leases>,
    gate: Arc<DeviationGate>,
    cancel: watch::Sender<bool>,
}

fn s1() -> SessionId {
    SessionId("s1".into())
}

fn kit(o: Opts) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let home = teff_core::testing::test_home(&project);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[plan]\nenforce=false\n").unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(&home), &project).unwrap();
    let cfg = AgentsCfg {
        message_timeout_s: o.timeout_s,
        max_messages_per_agent: 12,
        max_deviations_per_agent: o.max_deviations,
        deviation_auto_allow: o.auto_allow.into(),
        ..AgentsCfg::default()
    };
    let mut settings = prepared.settings.clone();
    settings.workflow.agents = cfg.clone();
    if o.block {
        settings.workflow.agent_entries.insert("orchestrator".into(), json!({"deviation": {"require_reason": Enforce::Block}}));
    }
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
    let verdict = o.verdict;
    let asker = Asker::scripted(Arc::new(move |_, _, qs| qs.iter().map(|_| answer(verdict)).collect()));
    let gate = Arc::new(DeviationGate::new(Arc::new(asker), mailbox.clone(), book.clone(), settings.clone(), leases.clone()));
    let (cancel, _) = watch::channel(false);
    Kit { _dir: dir, root, folder, db, settings, mailbox, book, leases, gate, cancel }
}

impl Kit {
    fn worker(&self, id: &str, write_set: &[&str]) -> (AgentId, ToolCx) {
        let agent = AgentId(id.into());
        let req = SpawnRequest {
            role: SubRole::Worker,
            task: Some("t1".into()),
            goal: "Rename the helper in src".into(),
            context: Vec::new(),
            write_set: write_set.iter().map(|s| s.to_string()).collect(),
            checks: vec!["cargo test -p core".into()],
            commands: Vec::new(),
            agent: None,
        };
        self.book.register(Contract::from_request(&agent, &s1(), &req, &["write".to_string()]));
        assert!(self.leases.try_acquire(&agent, &WriteSet { entries: req.write_set.clone() }));
        let cx = self.cx(Some(&agent), Some(write_set));
        (agent, cx)
    }

    fn cx(&self, agent: Option<&AgentId>, write_set: Option<&[&str]>) -> ToolCx {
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
            write_set: write_set.map(|s| Arc::new(WriteSet { entries: s.iter().map(|e| e.to_string()).collect() })),
            cancel: self.cancel.subscribe(),
            harness: teff_core::config::HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    fn refusal(&self, rel: &str) -> String {
        format!("outside write_set: {}", self.root.join(rel).display())
    }

    async fn write(&self, cx: &ToolCx, rel: &str, said: Option<&str>) -> Option<Outcome> {
        self.gate.on_write_refused(cx, "write", &json!({ "path": rel }), &self.refusal(rel), said).await
    }
}

fn reason_of(out: Option<Outcome>) -> String {
    match out {
        Some(Outcome::Refuse { reason }) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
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

/// Starts a write deviation on its own task so the test can answer or cancel the message it opens.
fn spawn_write(k: &Kit, cx: ToolCx, rel: &'static str) -> tokio::task::JoinHandle<Option<Outcome>> {
    let (gate, refusal) = (k.gate.clone(), k.refusal(rel));
    tokio::spawn(async move { gate.on_write_refused(&cx, "write", &json!({ "path": rel }), &refusal, None).await })
}

async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the call did not end").unwrap()
}

/// The six refusals of the unit and the check on the text each one had before the step was added.
async fn contract_cases() -> Vec<(&'static str, String)> {
    let mut out = Vec::new();

    let k = kit(Opts::new(Some(true)));
    let cx = k.cx(None, None);
    let appealed = k.gate.appeal(&cx, "subject", "a body that is long enough", &[]).await;
    out.push(("no_contract", reason_of(Some(appealed))));

    let k = kit(Opts::new(Some(true)));
    let (_holder, _) = k.worker("worker-2", &["docs/"]);
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    out.push(("leased", reason_of(k.write(&cx, "docs/a.md", None).await)));

    let mut o = Opts::new(Some(true));
    o.max_deviations = 1;
    let k = kit(o);
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    assert!(matches!(k.write(&cx, "docs/a.md", None).await, Some(Outcome::Allow { .. })));
    out.push(("deviation_budget", reason_of(k.write(&cx, "docs/b.md", None).await)));

    let mut o = Opts::new(None);
    o.timeout_s = 1;
    let k = kit(o);
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    let waited = tokio::time::timeout(Duration::from_secs(10), k.write(&cx, "docs/a.md", None)).await.expect("the wait ended");
    out.push(("no_decision", reason_of(waited)));

    let k = kit(Opts::new(None));
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    let task = spawn_write(&k, cx, "docs/a.md");
    let row = open_row(&k.mailbox).await;
    k.mailbox.answer(row.id, Decision::Deny, "not now", DecidedBy::Orchestrator).unwrap();
    out.push(("denied", reason_of(joined(task).await)));

    let k = kit(Opts::new(None));
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    let task = spawn_write(&k, cx, "docs/a.md");
    open_row(&k.mailbox).await;
    k.cancel.send(true).unwrap();
    out.push(("cancelled", reason_of(joined(task).await)));
    out
}

fn former_contract(name: &str) -> &'static str {
    match name {
        "no_contract" => "no task contract",
        "leased" => "leased by worker-2",
        "deviation_budget" => "deviation budget used (1)",
        "no_decision" => "no decision in time",
        "cancelled" => "cancelled",
        other => panic!("no former text for {other}"),
    }
}

#[tokio::test]
async fn every_contract_refusal_names_a_next_step() {
    let all = contract_cases().await;
    assert_eq!(all.len(), 6);
    for (name, text) in &all {
        let (_, step) = split(name, text);
        one_line(name, step);
    }
}

#[tokio::test]
async fn the_already_named_steps_are_not_doubled() {
    let mut o = Opts::new(Some(true));
    o.block = true;
    let k = kit(o);
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    let no_reason = reason_of(k.write(&cx, "docs/a.md", None).await);
    assert!(no_reason.starts_with("deviation refused: give a reason"), "{no_reason}");
    let appeal = k.gate.appeal(&cx, "subject", "short", &[]).await;
    let no_reason_appeal = reason_of(Some(appeal));
    assert!(no_reason_appeal.starts_with("deviation refused: give a reason"), "{no_reason_appeal}");

    let k = kit(Opts::new(Some(false)));
    let (_agent, cx) = k.worker("worker-1", &["src/"]);
    reason_of(k.write(&cx, "docs/a.md", Some("rename it for the task")).await);
    let again = reason_of(k.write(&cx, "docs/a.md", Some("rename it for the task")).await);
    assert!(again.starts_with("already refused: "), "{again}");
    for text in [&no_reason, &no_reason_appeal, &again] {
        assert!(!text.contains(NEXT), "{text}");
    }
}

// ---------------------------------------------------------------------------------------
// Git

/// A temp repository on `main` with one commit; `None` when git cannot run here.
fn repo(root: &Path) -> Option<Git> {
    let run = |args: &[&str]| Command::new("git").arg("-C").arg(root).args(args).output();
    match run(&["init", "-b", "main"]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skip: git cannot run here");
            return None;
        }
    }
    for (key, value) in [("user.name", "Test"), ("user.email", "test@example.invalid"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
        assert!(run(&["config", key, value]).unwrap().status.success());
    }
    std::fs::write(root.join("initial.rs"), "initial\n").unwrap();
    assert!(run(&["add", "initial.rs"]).unwrap().status.success());
    assert!(run(&["commit", "-m", "chore: initial"]).unwrap().status.success());
    let project = teff_store::project::discover(root).unwrap();
    Git::open(root, &project)
}

fn refused<T: std::fmt::Debug>(result: Result<T, GitError>) -> String {
    match result {
        Err(GitError::Refused(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn the_dirty_tree_refusal_names_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let Some(handle) = repo(dir.path()) else { return };
    std::fs::write(dir.path().join("loose.txt"), "loose\n").unwrap();
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let wave = Wave { id: "W1".into(), ..Default::default() };
    let text = refused(tokio::time::timeout(Duration::from_secs(60), waves.start_wave(&wave)).await.expect("timed out"));
    let (reason, step) = split("dirty_tree", &text);
    assert_eq!(reason, format!("working tree has 1 uncommitted files (workflow.git.dirty_tree = {})", cfg.dirty_tree));
    assert_eq!(step, "commit or stash the changes, or set workflow.git.dirty_tree to stash");
}

#[tokio::test]
async fn the_neverprune_refusals_name_a_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let Some(handle) = repo(dir.path()) else { return };
    let on_base = refused(neverprune::set(&handle, "main", Mark::Forever, "main").await);
    assert_eq!(on_base, "neverprune is refused on the default branch main; next: pick a branch other than main");
    let invalid = refused(neverprune::set(&handle, "bad name", Mark::Forever, "main").await);
    assert_eq!(invalid, "invalid branch name bad name; next: use a name that git accepts as a branch");
}

fn raw(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Commit {
    plan: Plan,
}

impl Pipeline for Commit {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            assert!(t.get::<WorkflowState>().is_some());
            if let Err(reason) = policy.plan_start(t, &self.plan).await {
                t.io().emit(Event::Error { message: reason }).await;
                return Ok(());
            }
            let task = self.plan.tasks[0].clone();
            let path = t.shared().root.join(&task.write_set[0]);
            std::fs::write(path, "changed\n").unwrap();
            let report = TaskReport { ok: true, summary: String::new(), changed: task.write_set.clone(), review: None, gate: None, deferred: Vec::new() };
            let routed = RoutedTask { task, role: Role::Worker, difficulty: 0.0, confidence: 1.0, attempt: 1, fix: None };
            policy.task_done(t, &self.plan, &routed, &report).await;
            policy.plan_done(t, &self.plan, std::slice::from_ref(&report)).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_commit_subject_refusal_names_the_form() {
    let env = loop_common::Env::new();
    if repo(&env.root).is_none() {
        return;
    }
    let plan = Plan {
        decisions: Vec::new(),
        understanding: "Add Search Support".into(),
        tasks: vec![TaskPlan { id: "T0".into(), title: "add search".into(), write_set: vec!["a.rs".into()], ..Default::default() }],
    };
    configure(&env.home(), false, "", Some(json!({"git": {"commit": "per_task", "push": "never", "dirty_tree": "continue"}})));
    let provider = ScriptedProvider::new(vec![done("feat: add search"); 2]);
    let opened = open(&env.home(), &env.root, provider, standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        b.pipeline(Arc::new(Commit { plan }));
        b.hook(FnHook::new("rename", &[HookKind::PreGit], |ev| {
            if matches!(ev, HookEvent::PreGit { action, .. } if action == "commit") {
                serde_json::from_value::<HookReply>(json!({"input": {"message": "feat: generated"}})).unwrap()
            } else {
                HookReply::default()
            }
        }));
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "execute").await;
    finish(front, handle).await;
    let reasons: Vec<&String> = events.iter().filter_map(|e| if let Event::Denied { action, reason } = e { (action == "git commit").then_some(reason) } else { None }).collect();
    assert_eq!(reasons.len(), 1, "{events:?}");
    assert_eq!(reasons[0], "invalid commit subject; next: write the subject as {unit}: {what changed for a user}");
    assert_eq!(raw(&env.root, &["log", "-1", "--format=%s"]), "chore: initial", "nothing was committed");
}

// ---------------------------------------------------------------------------------------
// Budget stop and prompt hook

fn budget_settings() -> Settings {
    let mut workflow = Workflow::default();
    workflow.kernel.enabled = false;
    workflow.budget.session_usd = 1.0;
    Settings { config: Config::default(), workflow, instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

#[tokio::test]
async fn the_budget_stop_names_a_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES ('s1',NULL,'orchestrator','manual','efficient',0,0)", [])?;
        tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,cost_usd,created_at) VALUES (lower(hex(randomblob(16))),'s1',1,'test','test',?1,1)", [1.0])?;
        Ok(())
    })
    .unwrap();
    let guard = BudgetGuard::new(db.clone(), 1.0);
    let picked: Picked = StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).pick(Role::Orchestrator).unwrap();
    let (events, _rx) = tokio::sync::mpsc::channel(128);
    let (_cancel, watch) = watch::channel(false);
    let io = TurnIo::detached(1, events, watch, Approvals::DenyAll);
    let got = guard.before_model_call(&s1(), &picked, &budget_settings(), &io).await;
    assert_eq!(got, Err("budget reached; next: ask the user to continue with /budget or end the session".to_string()));
}

async fn prompt_denial(reason: Option<&'static str>) -> String {
    let env = loop_common::Env::new();
    let script = ScriptedProvider::new(vec![text_reply("unused")]);
    let hook = FnHook::new("gate", &[HookKind::UserPrompt], move |_| HookReply { decision: Some(HookDecision::Deny), reason: reason.map(str::to_string), ..HookReply::default() });
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.hook(hook);
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let denied: Vec<String> = events.iter().filter_map(|e| if let Event::Denied { action, reason } = e { (action == "prompt").then(|| reason.clone()) } else { None }).collect();
    assert_eq!(denied.len(), 1, "{events:?}");
    denied.into_iter().next().unwrap()
}

#[tokio::test]
async fn a_prompt_hook_denial_names_a_next_step_once() {
    let default = prompt_denial(None).await;
    assert_eq!(default, "blocked by a hook; next: change the prompt the hook named, or ask the user");
    let supplied = prompt_denial(Some("no secrets in prompts")).await;
    assert!(supplied.starts_with("no secrets in prompts; next: "), "{supplied}");
    let own = prompt_denial(Some("no secrets; next: remove them")).await;
    assert_eq!(own, "no secrets; next: remove them");
    for text in [&default, &supplied, &own] {
        assert_eq!(text.matches("next:").count(), 1, "{text}");
    }
}

#[tokio::test]
async fn the_reason_before_next_is_unchanged() {
    for (name, text) in contract_cases().await {
        let (reason, _) = split(name, &text);
        if name == "denied" {
            assert!(reason.contains("denied") && reason.contains("not now"), "{reason}");
        } else {
            assert_eq!(reason, former_contract(name), "{name}");
        }
    }
}
