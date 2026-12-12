//! Review leftovers of 42-W2 and 42-W3: a git error in verify, a reverted hunk, the revert command's declared path, the window of the model that overflowed.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, FnHook, finish, next_event, run_turn};
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::hooks::{HookDecision, HookEvent, HookKind, HookReply};
use teff_core::kernel::recover::{Recover, RecoverCx, Recovery};
use teff_core::kernel::revert::run as revert_run;
use teff_core::kernel::types::{Finding, KernelState, Milestone, PauseReason, RevertOutcome, Severity, Size, VerifyOutcome};
use teff_core::kernel::verify::run as verify_run;
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{Capabilities, Message, ModelEntry, Part, Provider, ProviderError, Role as MsgRole, Usage, WireFormat};
use teff_store::evidence::rows_of;

type Body<R> = Box<dyn for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send>;

/// Runs `body` once inside the session's turn and keeps its result, or the message of its panic.
struct Scenario<R> {
    body: Mutex<Option<Body<R>>>,
    out: Arc<Mutex<Option<Result<R, String>>>>,
}

impl<R: Send + 'static> Pipeline for Scenario<R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let body = self.body.lock().unwrap().take().expect("one turn");
            let done = AssertUnwindSafe(body(t)).catch_unwind().await.map_err(|p| {
                p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
            });
            *self.out.lock().unwrap() = Some(done);
            Ok(())
        })
    }
}

/// Opens a session over the project in `env` and runs `body` in its turn; the events of the turn come back too.
async fn in_turn<R, F>(env: &Env, workflow: Value, models: Arc<dyn Models>, hooks: Vec<Arc<FnHook>>, body: F) -> (R, Vec<Event>)
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "[index]\nenabled = false\n", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        for hook in hooks {
            b.hook(hook);
        }
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    // With the code index off its status note can come before SessionStarted.
    loop {
        match next_event(&mut front).await {
            Event::SessionStarted { .. } => break,
            Event::StatusNote { .. } => {}
            other => panic!("expected SessionStarted, got {other:?}"),
        }
    }
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let done = out.lock().unwrap().take().expect("the body ran");
    match done {
        Ok(result) => (result, events),
        Err(message) => panic!("{message}"),
    }
}

fn no_model() -> Arc<dyn Models> {
    kit::Fleet::single(ScriptedProvider::new(vec![]))
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A repository with one commit holding `src/lib.rs` and `lib.txt`; returns that commit.
fn repo(root: &Path) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    write(root, "src/lib.rs", "fn a() {}\n");
    write(root, "lib.txt", "nothing\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: base"]);
    git(root, &["rev-parse", "HEAD"])
}

fn milestone(id: &str, commands: &[String]) -> Milestone {
    Milestone {
        id: id.into(),
        title: "change a".into(),
        goal: "change a".into(),
        write_set: vec!["src/lib.rs".into()],
        commands: commands.to_vec(),
        done: false,
    }
}

fn blocker(file: &str, line: u32, claim: &str) -> Finding {
    Finding { severity: Severity::Blocker, file: file.into(), line, claim: claim.into(), evidence: format!("evidence for {claim}") }
}

fn reply_json(approved: bool, findings: &[Value]) -> String {
    json!({"approved": approved, "findings": findings}).to_string()
}

fn finding_json(f: &Finding) -> Value {
    json!({"severity": f.severity.as_str(), "file": f.file, "line": f.line, "claim": f.claim, "evidence": f.evidence})
}

fn status_notes(events: &[Event], key: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::StatusNote { key: k, text } if k == key => Some(text.clone()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Behaviour 1: a `changed_since` error is a pause, never a silent skip.

/// With `.git/info/exclude` a FIFO, both `git diff` and `git ls-files` (the second half of `changed_since`) wait in its open; a thread lets the diff read it empty and kills `ls-files`, so `changed_since` fails after the diff succeeded. Linux only: it reads the kernel wait channel.
#[tokio::test]
async fn changed_since_error_pauses() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/lib.rs", "fn a() { 1; }\n");
    let root = env.root.clone();
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let (outcome, events) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let exclude = root.join(".git").join("info").join("exclude");
            let _ = std::fs::remove_file(&exclude);
            let made = Command::new("mkfifo").arg(&exclude).status().expect("mkfifo runs");
            assert!(made.success(), "mkfifo failed");
            let (tag, fifo) = (env_tag(&root), exclude.clone());
            std::thread::spawn(move || {
                // Processes of this test's repository only (its temp folder name is unique); bounded at about 10 s.
                let started = std::time::Instant::now();
                let mut shown = false;
                for _ in 0..1000 {
                    let listing = Command::new("ps").args(["-eo", "pid=,wchan:32=,args="]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
                    let ours: Vec<&str> = listing.lines().map(str::trim).filter(|l| l.contains(&tag)).collect();
                    // A diff waiting in the FIFO open gets a writer that closes at once: it reads an empty exclude file.
                    if ours.iter().any(|l| l.contains(" diff ") && l.contains("wait_for_partner")) {
                        drop(std::fs::OpenOptions::new().write(true).open(&fifo).expect("the FIFO opens for the waiting diff"));
                    }
                    let pid = ours.iter().find(|l| l.contains(" ls-files ") && l.contains("--others")).and_then(|l| l.split_whitespace().next().map(str::to_string));
                    if let Some(pid) = pid {
                        let killed = Command::new("kill").args(["-9", &pid]).status();
                        eprintln!("diag: killed {pid} after {:?}: {killed:?}", started.elapsed());
                        return;
                    }
                    if !shown && started.elapsed() > std::time::Duration::from_secs(3) {
                        shown = true;
                        let git: Vec<&str> = listing.lines().filter(|l| l.contains("git")).collect();
                        eprintln!("diag: tag {tag}; no ls-files after 3 s; git processes (pid wchan args): {git:#?}");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                eprintln!("diag: gave up after {:?}", started.elapsed());
            });
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let outcome = verify_run(t, &mut st, &milestone("M1", &[]), &base, "no check").await;
            std::fs::remove_file(&exclude).unwrap();
            outcome
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Pause { reason: PauseReason::Failure, open: vec![] });
    assert!(script.requests().is_empty(), "no review of a change nobody could list");
    let notes = status_notes(&events, "verify");
    assert!(notes.iter().any(|text| text.starts_with("verify: git status failed: ")), "the git error is in the text: {notes:?}");
}

/// The unique temp folder name in a test repository's path.
fn env_tag(root: &Path) -> String {
    root.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string())
}

// ---------------------------------------------------------------------------------------
// Behaviour 2: a finding whose file has no hunk left is closed.

#[tokio::test]
async fn reverted_hunk_closes_its_finding() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/lib.rs", "fn a() { 1; }\n");
    let root = env.root.clone();
    let found = blocker("src/lib.rs", 1, "the body is wrong");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(false, &[finding_json(&found)]))]);
    let ((first, second), _) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let m = milestone("M1", &[]);
            let first = verify_run(t, &mut st, &m, &base, "no check").await;
            write(&root, "src/lib.rs", "fn a() {}\n");
            let second = verify_run(t, &mut st, &m, &base, "no check").await;
            (first, second)
        })
    })
    .await;
    assert_eq!(first, VerifyOutcome::Findings(vec![found]));
    assert_eq!(second, VerifyOutcome::Approved { minor: vec![] }, "the writer reverted the hunk: nothing is open");
    assert_eq!(script.requests().len(), 1, "the empty diff is not reviewed again");
}

// ---------------------------------------------------------------------------------------
// Behaviour 3: the revert command goes through the declared path.

/// A command that writes `marker` and has `test` in its text, so the revert run picks it.
fn marker_command(marker: &Path) -> String {
    if cfg!(windows) {
        format!("Set-Content -Path '{}' -Value test", marker.display())
    } else {
        format!("printf test > '{}'", marker.display())
    }
}

#[tokio::test]
async fn revert_runs_through_declared_path() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "tests/new_test.txt", "x\n");
    let marker = env.root.join("revert-marker.txt");
    let command = marker_command(&marker);
    let deny = FnHook::new("deny-revert", &[HookKind::PreTool], |ev| match ev {
        HookEvent::PreTool { tool, input, .. } if tool.as_str() == "shell" && input.to_string().contains("revert-marker") => {
            HookReply { decision: Some(HookDecision::Deny), reason: Some("blocked by the test hook".into()), ..Default::default() }
        }
        _ => HookReply::default(),
    });
    let ((outcome, rows), _) = in_turn(&env, json!({}), no_model(), vec![deny], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = revert_run(t, &st, &milestone("M1", &[command]), &base, &["tests/new_test.txt".to_string()]).await;
            (outcome, rows_of(t.db(), &st.session).unwrap())
        })
    })
    .await;
    let RevertOutcome::Skipped(reason) = outcome else { panic!("expected Skipped, got {outcome:?}") };
    assert!(reason.contains("declared command refused") && reason.contains("blocked by the test hook"), "{reason}");
    assert!(!marker.exists(), "the refused command did not run");
    assert!(rows.is_empty(), "a refused command writes no row: {rows:?}");
}

/// A shell that kills itself returns no exit code; the 10-minute timeout and a cancel end the same way.
#[tokio::test]
async fn revert_without_exit_code_is_skipped() {
    if !cfg!(unix) {
        return;
    }
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "tests/new_test.txt", "x\n");
    let command = "kill -9 $$; echo test".to_string();
    let (outcome, _) = in_turn(&env, json!({}), no_model(), vec![], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            revert_run(t, &st, &milestone("M1", &[command]), &base, &["tests/new_test.txt".to_string()]).await
        })
    })
    .await;
    let RevertOutcome::Skipped(reason) = outcome else { panic!("expected Skipped, got {outcome:?}") };
    assert!(!reason.is_empty(), "the reason is kept");
}

// ---------------------------------------------------------------------------------------
// Behaviour 4: the rebuilt history is measured against the window of the model that overflowed.

fn key_of(model: &str) -> ModelKey {
    ModelKey { provider: "scripted".into(), model: model.into() }
}

fn entry(model: &str, context: u64) -> ModelEntry {
    ModelEntry {
        id: model.into(),
        format: WireFormat::ChatCompletions,
        base_url: None,
        context,
        max_output: 4096,
        price: None,
        caps: Capabilities { image_input: false, tools: true, parallel_tools: true, reasoning: false, cache_breakpoints: false },
    }
}

fn choice(model: &str, context: u64) -> ModelChoice {
    ModelChoice { image_input: false, key: key_of(model), variant: None, context, tools: true, reasoning: false, price: None, has_key: true }
}

/// Two models: `small` (the one that overflows) and `large` (the Utility model every role picks).
struct TwoModels {
    provider: Arc<dyn Provider>,
}

impl Models for TwoModels {
    fn pick(&self, _role: Role) -> Result<Picked, PickError> {
        Ok(Picked { provider: self.provider.clone(), key: key_of("large"), entry: entry("large", 1_000_000), effort: None })
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }

    fn choices(&self) -> Vec<ModelChoice> {
        vec![choice("small", 10_000), choice("large", 1_000_000)]
    }
}

fn filler(n: usize) -> String {
    "lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(n / 50 + 2).chars().take(n).collect()
}

fn turn_messages(turn: i64, result_text: &str) -> Vec<Message> {
    let id = format!("c{turn}");
    vec![
        Message { role: MsgRole::User, parts: vec![Part::Text(format!("question {turn}"))] },
        Message {
            role: MsgRole::Assistant,
            parts: vec![
                Part::Text(format!("looking at turn {turn}")),
                Part::ToolCall { id: id.clone(), name: "read".into(), args: json!({ "path": "src/a.rs" }) },
            ],
        },
        Message { role: MsgRole::Tool, parts: vec![Part::ToolResult { id, content: result_text.into(), is_error: false }] },
        Message { role: MsgRole::Assistant, parts: vec![Part::Text(format!("answer {turn}"))] },
    ]
}

#[tokio::test]
async fn fit_window_uses_the_overflowing_model() {
    let env = Env::new();
    let models: Arc<dyn Models> = Arc::new(TwoModels { provider: Arc::new(ScriptedProvider::new(vec![])) });
    let (recoveries, _) = in_turn(&env, json!({"kernel": {"enabled": true}}), models, vec![], move |t| {
        Box::pin(async move {
            for turn in 1..=3 {
                for m in turn_messages(turn, &format!("fn t{turn}()\n{}", filler(500))) {
                    t.agent().push_message(turn as u32, m).unwrap();
                }
            }
            // About 30000 tokens: inside the large window, far outside the small one.
            t.agent().push_message(4, Message::user(filler(120_000))).unwrap();
            let (shared, session, turn) = (t.shared().clone(), t.session().clone(), t.number());
            let mut recoveries = Vec::new();
            for model in ["small", "large"] {
                let key = key_of(model);
                let mut recover = Recover::default();
                let (agent, io) = t.split();
                let cx = RecoverCx { shared: &shared, context: agent.context_mut(), session: &session, io, turn, key: &key, sent_tokens: 100_000 };
                recoveries.push(recover.on_overflow(cx).await);
            }
            recoveries
        })
    })
    .await;
    assert_eq!(recoveries, [Recovery::Pause, Recovery::Retry], "the small model's window decides, not the Utility model's");
}
