//! A milestone starts in a fresh context and its one writer works under the kernel lease.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, FnHook, finish, run_turn, started};
use serde_json::json;
use teff_core::engine::{EngineBuilder, EngineError, Pipeline, Turn};
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::kernel::milestone::{brief, pointers, start, work};
use teff_core::kernel::types::{CheckpointRecord, KernelState, Milestone, Size, WorkDone};
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step, text_reply, tool_reply};
use teff_provider::{Message, Part, ProviderError, Role as MsgRole};
use teff_store::Db;

fn milestone(id: &str, title: &str, write_set: &[&str], commands: &[&str]) -> Milestone {
    Milestone {
        id: id.into(),
        title: title.into(),
        goal: format!("goal of {title}"),
        write_set: write_set.iter().map(|p| (*p).to_string()).collect(),
        commands: commands.iter().map(|c| (*c).to_string()).collect(),
        done: false,
    }
}

fn record(milestone: u32, commit: Option<&str>) -> CheckpointRecord {
    CheckpointRecord {
        milestone,
        commit: commit.map(str::to_string),
        evidence_ids: Vec::new(),
        minor: Vec::new(),
        rejected: Vec::new(),
        note: String::new(),
    }
}

// ---------------------------------------------------------------------------------------
// brief and pointers: pure functions.

const PLAN: &str = "# Plan\n- M1 Add parser\n- M2 Wire the command";

#[test]
fn brief_is_deterministic() {
    let m = milestone("M1", "Add parser", &["src/parse.rs"], &["cargo test parse"]);
    let lines = vec!["M0 abc1234: Scaffold".to_string()];
    let first = brief("add a parser", PLAN, &m, &lines, Some("M0 checkpointed as abc1234"));
    let second = brief("add a parser", PLAN, &m, &lines, Some("M0 checkpointed as abc1234"));
    assert_eq!(first, second);
    assert!(!first.is_empty());
}

#[test]
fn brief_holds_the_five_parts() {
    let m = milestone("M1", "Add parser", &["src/parse.rs"], &["cargo test parse"]);
    let lines = vec!["M0 abc1234: Scaffold".to_string()];
    let text = brief("add a parser", PLAN, &m, &lines, Some("M0 checkpointed as abc1234"));
    for part in [
        "Request: add a parser",
        "- M1 Add parser",
        "This milestone",
        "M1",
        "Add parser",
        "goal of Add parser",
        "src/parse.rs",
        "cargo test parse",
        "Earlier work in these paths",
        "M0 abc1234: Scaffold",
        "Last checkpoint",
        "M0 checkpointed as abc1234",
    ] {
        assert!(text.contains(part), "missing `{part}` in:\n{text}");
    }
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("missing `{needle}`"));
    assert!(at("Plan") < at("This milestone") && at("This milestone") < at("Earlier work in these paths"));
    assert!(at("Earlier work in these paths") < at("Last checkpoint"));

    let none = brief("add a parser", PLAN, &m, &[], None);
    let (_, after) = none.split_once("Last checkpoint").expect("the section is always there");
    assert!(after.contains("none"), "no record reads `none`: {after}");
}

#[test]
fn pointers_only_for_shared_paths() {
    let milestones = vec![
        milestone("A", "Parser", &["src/a.rs"], &[]),
        milestone("B", "Docs", &["docs/b.md"], &[]),
        milestone("C", "Lexer", &["src/c.rs"], &[]),
        milestone("D", "Wire", &["src/a.rs", "src/c.rs"], &[]),
    ];
    let current = &milestones[3];
    let records = [record(0, Some("abc1234")), record(1, Some("def5678")), record(2, None)];
    assert_eq!(pointers(&records, &milestones, current), ["C none: Lexer", "A abc1234: Parser"]);
    assert!(pointers(&records[1..2], &milestones, current).is_empty(), "a disjoint write set gives no line");
}

#[test]
fn pointers_are_capped_and_newest_first() {
    let mut milestones: Vec<Milestone> = (0..10).map(|i| milestone(&format!("M{i:02}"), &format!("Step {i}"), &["src/shared.rs"], &[])).collect();
    milestones.push(milestone("M10", "Current", &["src/shared.rs"], &[]));
    let records: Vec<CheckpointRecord> = (0..10).map(|i| record(i, Some(&format!("c{i:07}")))).collect();
    let lines = pointers(&records, &milestones, &milestones[10]);
    assert_eq!(lines.len(), 8);
    assert_eq!(lines[0], "M09 c0000009: Step 9");
    assert_eq!(lines[7], "M02 c0000002: Step 2");
}

// ---------------------------------------------------------------------------------------
// A job run from inside a turn of a real session, with a scripted writer.

type Job<P, R> = for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>;

struct Run<P, R> {
    job: Job<P, R>,
    param: P,
    out: Arc<Mutex<Option<R>>>,
}

impl<P: Send + Sync + 'static, R: Send + 'static> Pipeline for Run<P, R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let result = (self.job)(t, &self.param).await;
            *self.out.lock().unwrap() = Some(result);
            Ok(())
        })
    }
}

fn init_git(root: &Path) {
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("README.md"), "base\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-m", "chore: base"]);
}

struct Staged<R> {
    result: R,
    events: Vec<Event>,
    root: PathBuf,
    _env: Env,
}

/// Runs `job` in one turn of a kernel-mode session over a git project whose model is `script`.
async fn staged<P: Send + Sync + 'static, R: Send + 'static>(
    script: ScriptedProvider,
    job: Job<P, R>,
    param: P,
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> Staged<R> {
    let env = Env::new();
    init_git(&env.root);
    kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": true}})));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
        extra(b);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take().expect("the job ran");
    let root = env.root.clone();
    Staged { result, events, root, _env: env }
}

fn user_texts(history: &[Message]) -> Vec<String> {
    history
        .iter()
        .filter(|m| m.role == MsgRole::User)
        .map(|m| {
            m.parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

struct Text(String);

struct Started {
    epoch_before: u32,
    epoch_after: u32,
    prefix_kept: bool,
    history: Vec<Message>,
}

fn start_job<'a, 'b>(t: &'a mut Turn<'b>, brief_text: &'a Text) -> BoxFuture<'a, Started> {
    Box::pin(async move {
        let agent = t.agent();
        agent.push_message(1, Message::user("the old request")).unwrap();
        agent.push_message(1, Message { role: MsgRole::Assistant, parts: vec![Part::Text("an old reply".into())] }).unwrap();
        let (prefix, epoch_before) = (agent.context().prefix().clone(), agent.context().epoch());
        start(agent, &brief_text.0);
        Started {
            epoch_before,
            epoch_after: agent.context().epoch(),
            prefix_kept: *agent.context().prefix() == prefix,
            history: agent.context().history().to_vec(),
        }
    })
}

#[tokio::test]
async fn start_replaces_history_and_keeps_prefix() {
    let ran = staged(ScriptedProvider::new(vec![]), start_job, Text("BRIEF: milestone M1".into()), |_| {}).await;
    let started = ran.result;
    assert_eq!(started.history, [Message::user("BRIEF: milestone M1")], "one user message holding the brief");
    assert!(started.prefix_kept, "blocks 1 to 5 are not touched");
    assert_eq!(started.epoch_after, started.epoch_before + 1);
}

/// What `work` was called with, one entry per call.
struct WorkCase {
    milestone: Milestone,
    feedback: Vec<Option<String>>,
    held_by: Option<String>,
}

struct WorkRun {
    results: Vec<Result<WorkDone, String>>,
    lease_in_memory: Vec<Option<String>>,
    /// The `lease` of the saved row after each call; `None` when no row exists.
    lease_saved: Vec<Option<Option<String>>>,
    epochs: Vec<u32>,
    user_texts: Vec<Vec<String>>,
}

fn work_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a WorkCase) -> BoxFuture<'a, WorkRun> {
    Box::pin(async move {
        let mut st = KernelState::new(&t.session().0, Size::Small);
        if let Some(holder) = &case.held_by {
            st.acquire_lease(holder).unwrap();
        }
        let mut run = WorkRun { results: Vec::new(), lease_in_memory: Vec::new(), lease_saved: Vec::new(), epochs: Vec::new(), user_texts: Vec::new() };
        for feedback in &case.feedback {
            run.results.push(work(t, &mut st, &case.milestone, feedback.as_deref()).await);
            run.lease_in_memory.push(st.lease.clone());
            run.lease_saved.push(KernelState::load(t.db(), &st.session).unwrap().map(|saved| saved.lease));
            run.epochs.push(t.agent().context().epoch());
            run.user_texts.push(user_texts(t.agent().context().history()));
        }
        run
    })
}

fn case(feedback: &[Option<&str>], held_by: Option<&str>) -> WorkCase {
    WorkCase {
        milestone: milestone("M1", "Add parser", &["a.txt", "b.txt"], &["cargo test"]),
        feedback: feedback.iter().map(|f| f.map(str::to_string)).collect(),
        held_by: held_by.map(str::to_string),
    }
}

/// A hook that keeps the saved `lease` of the session at every tool call.
fn lease_probe(seen: Arc<Mutex<Vec<Option<String>>>>) -> impl FnOnce(&mut EngineBuilder) + Send + 'static {
    move |b: &mut EngineBuilder| {
        let db: Arc<Db> = b.db().expect("a database").clone();
        b.hook(FnHook::new("lease-probe", &[HookKind::PreTool], move |event| {
            if let HookEvent::PreTool { session, .. } = event {
                seen.lock().unwrap().push(KernelState::load(&db, &session.0).unwrap().and_then(|saved| saved.lease));
            }
            HookReply::default()
        }));
    }
}

#[tokio::test]
async fn work_holds_lease_and_releases_it() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let script = ScriptedProvider::new(vec![tool_reply("", &[("c1", "echo", json!({"text": "hi"}))]), text_reply("done")]);
    let ran = staged(script, work_job, case(&[None], None), lease_probe(seen.clone())).await;
    assert!(kit::errors(&ran.events).is_empty(), "{:?}", ran.events);
    assert!(ran.result.results[0].is_ok(), "{:?}", ran.result.results);
    assert_eq!(*seen.lock().unwrap(), [Some("writer".to_string())], "during the run the saved lease is `writer`");
    assert_eq!(ran.result.lease_in_memory, [None]);
    assert_eq!(ran.result.lease_saved, [Some(None)], "released and saved");

    let failing = ScriptedProvider::steps(vec![Step::Fail(ProviderError::BadRequest { message: "the model is down".into() })]);
    let ran = staged(failing, work_job, case(&[None], None), |_| {}).await;
    assert!(ran.result.results[0].is_err(), "a model failure is an Err of work: {:?}", ran.result.results);
    assert_eq!(ran.result.lease_in_memory, [None]);
    assert_eq!(ran.result.lease_saved, [Some(None)], "the lease is released after an error too");
}

#[tokio::test]
async fn second_writer_is_refused() {
    let script = ScriptedProvider::new(vec![text_reply("must not be asked")]);
    let ran = staged(script.clone(), work_job, case(&[None], Some("other")), |_| {}).await;
    let Err(message) = &ran.result.results[0] else {
        panic!("the second writer must be refused: {:?}", ran.result.results);
    };
    assert!(message.contains("lease held by other"), "{message}");
    assert!(script.requests().is_empty(), "no model call");
}

#[tokio::test]
async fn feedback_goes_to_same_context() {
    let script = ScriptedProvider::new(vec![text_reply("first pass"), text_reply("second pass")]);
    let ran = staged(script.clone(), work_job, case(&[None, Some("check failed: 2 tests red")], None), |_| {}).await;
    let run = ran.result;
    assert!(run.results.iter().all(Result::is_ok), "{:?}", run.results);
    assert_eq!(run.user_texts[0], ["begin"]);
    assert_eq!(run.user_texts[1], ["begin", "check failed: 2 tests red"], "one more user message, no new context");
    assert_eq!(run.epochs[0], run.epochs[1], "the epoch is kept");
    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    let second = kit::request_text(&requests[1]);
    assert!(second.contains("begin") && second.contains("check failed: 2 tests red"), "{second}");
}

#[tokio::test]
async fn files_written_counts_distinct_paths() {
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "one\n"})), ("w2", "write", json!({"path": "b.txt", "content": "two\n"}))]),
        tool_reply("", &[("w3", "write", json!({"path": "a.txt", "content": "three\n"}))]),
        text_reply("written"),
    ]);
    let ran = staged(script, work_job, case(&[None], None), |_| {}).await;
    assert!(kit::errors(&ran.events).is_empty(), "{:?}", ran.events);
    assert_eq!(std::fs::read_to_string(ran.root.join("a.txt")).unwrap(), "three\n");
    assert!(ran.root.join("b.txt").is_file());
    assert_eq!(ran.result.results, [Ok(WorkDone { files_written: 2 })]);
}
