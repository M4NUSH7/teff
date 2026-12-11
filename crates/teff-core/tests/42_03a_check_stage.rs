//! The check stage: the harness runs the declared commands itself and keeps one evidence row per command.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, FnHook, finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::config::Checks;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::runner::{CHECK_TIMEOUT, run, run_detailed, run_with_timeout};
use teff_core::hooks::{HookDecision, HookEvent, HookKind, HookReply};
use teff_core::kernel::check::{commands_for, rounds, run as check_run};
use teff_core::kernel::evidence::rows_for;
use teff_core::kernel::types::{CheckOutcome, KernelState, Milestone, PauseReason, Size};
use teff_core::models::Models;
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_store::evidence::{output_sha256, rows_of};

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

/// Opens a session with the project `workflow` settings and runs `body` in its turn; the events of the turn come back too.
async fn in_turn<R, F>(env: &Env, workflow: Value, hooks: Vec<Arc<FnHook>>, body: F) -> (R, Vec<Event>)
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let models: Arc<dyn Models> = kit::Fleet::single(ScriptedProvider::new(vec![]));
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        for hook in hooks {
            b.hook(hook);
        }
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let done = out.lock().unwrap().take().expect("the body ran");
    match done {
        Ok(result) => (result, events),
        Err(message) => panic!("{message}"),
    }
}

/// A command that prints `text` and a newline, then exits with `code`.
fn say(text: &str, code: i32) -> String {
    if cfg!(windows) {
        format!("[Console]::Out.Write(\"{text}`n\"); exit {code}")
    } else {
        format!("printf '{text}\\n'; exit {code}")
    }
}

fn milestone(id: &str, commands: &[String]) -> Milestone {
    Milestone {
        id: id.into(),
        title: "add search".into(),
        goal: "add search".into(),
        write_set: vec!["src/search.rs".into()],
        commands: commands.to_vec(),
        done: false,
    }
}

#[tokio::test]
async fn detailed_run_reports_exit_code_and_hash() {
    let env = Env::new();
    let root = env.root.clone();
    let command = say("abc", 3);
    let asked = command.clone();
    let (d, _) = in_turn(&env, json!({}), vec![], move |t| Box::pin(async move { run_detailed(&asked, &root, t.io()).await })).await;
    assert_eq!(d.exit_code, Some(3));
    assert_eq!(d.sha256, output_sha256(b"abc\n"));
    assert!(!d.run.ok);
    assert_eq!(d.run.command, command);
    assert_eq!(d.blob, b"abc\n");
    assert!(d.started_ms > 0 && d.finished_ms >= d.started_ms, "{} {}", d.started_ms, d.finished_ms);
}

#[tokio::test]
async fn detailed_blob_is_capped_but_hash_covers_all() {
    let env = Env::new();
    let root = env.root.clone();
    let command = if cfg!(windows) {
        "[Console]::Out.Write((\"a\" * 102400) + (\"b\" * 102400))".to_string()
    } else {
        "head -c 102400 /dev/zero | tr '\\0' a; head -c 102400 /dev/zero | tr '\\0' b".to_string()
    };
    let (d, _) = in_turn(&env, json!({}), vec![], move |t| Box::pin(async move { run_detailed(&command, &root, t.io()).await })).await;
    let mut whole = vec![b'a'; 102_400];
    whole.extend(vec![b'b'; 102_400]);
    assert_eq!(d.exit_code, Some(0));
    assert_eq!(d.blob.len(), 64 * 1024);
    assert_eq!(d.blob, vec![b'b'; 64 * 1024], "the blob is the last bytes of the output");
    assert_eq!(d.sha256, output_sha256(&whole), "the hash covers the whole output");
}

#[tokio::test]
async fn run_and_run_with_timeout_unchanged() {
    let env = Env::new();
    let root = env.root.clone();
    let command = say("abc", 3);
    let asked = command.clone();
    let ((plain, timed), _) = in_turn(&env, json!({}), vec![], move |t| {
        Box::pin(async move {
            let plain = run(&asked, &root, t.io()).await;
            let timed = run_with_timeout(&asked, &root, t.io(), CHECK_TIMEOUT).await;
            (plain, timed)
        })
    })
    .await;
    for run in [&plain, &timed] {
        assert!(!run.ok);
        assert_eq!(run.command, command);
        assert_eq!(run.tail, "abc\n");
    }
    assert_eq!(plain.tail, timed.tail);
}

#[test]
fn commands_for_small_medium_large() {
    let checks = Checks { typecheck: Some("tc".into()), lint: Some("ln".into()), test: Some("ts".into()), ..Default::default() };
    let large = milestone("M1", &["build".into(), String::new(), "ts".into(), "build".into(), "ln".into()]);
    assert_eq!(commands_for(Size::Small, &large, &checks), ["tc", "ln"]);
    assert_eq!(commands_for(Size::Medium, &large, &checks), ["tc", "ln", "ts"]);
    assert_eq!(commands_for(Size::Large, &large, &checks), ["build", "ts", "ln"], "the milestone commands, not the declared checks");
    let twice = Checks { typecheck: Some("same".into()), lint: Some("same".into()), test: Some(String::new()), ..Default::default() };
    assert_eq!(commands_for(Size::Medium, &large, &twice), ["same"], "an empty and a repeated command are removed");
    assert!(commands_for(Size::Small, &large, &Checks::default()).is_empty());
}

#[tokio::test]
async fn passing_run_writes_one_row_per_command() {
    let env = Env::new();
    let (typecheck, lint) = (say("one", 0), say("two", 0));
    let workflow = json!({"checks": {"typecheck": typecheck, "lint": lint}});
    let (declared, linted) = (typecheck.clone(), lint.clone());
    let ((outcome, found, seen), _) = in_turn(&env, workflow, vec![], move |t| {
        Box::pin(async move {
            let checks = &t.settings().workflow.checks;
            let seen = (checks.typecheck.clone(), checks.lint.clone());
            let st = KernelState::new(&t.session().0, Size::Small);
            let outcome = check_run(t, &st, &milestone("M1", &[])).await;
            (outcome, rows_for(t.db(), &st.session, "M1").unwrap(), seen)
        })
    })
    .await;
    assert_eq!(seen, (Some(declared.clone()), Some(linted.clone())), "the settings hold the declared checks");
    assert_eq!(outcome, CheckOutcome::Passed);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found.iter().map(|r| r.command.clone()).collect::<Vec<_>>(), [declared, linted]);
    assert!(found.iter().all(|r| r.exit_code == Some(0) && r.milestone.as_deref() == Some("M1")));
    assert_eq!(found[0].output_sha256, output_sha256(b"one\n"));
    assert_eq!(found[1].output_blob, b"two\n");
}

#[tokio::test]
async fn failing_run_returns_shaped_tail() {
    let env = Env::new();
    let command = if cfg!(windows) {
        "[Console]::Out.Write((\"y\" * 6000) + \"`nERROR: \" + (\"bo\" + \"om\") + \"`n\"); exit 2".to_string()
    } else {
        "head -c 6000 /dev/zero | tr '\\0' y; printf '\\nERROR: %s%s\\n' bo om; exit 2".to_string()
    };
    let asked = command.clone();
    let (outcome, _) = in_turn(&env, json!({}), vec![], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            check_run(t, &st, &milestone("M1", &[asked])).await
        })
    })
    .await;
    let CheckOutcome::Failed { tail } = outcome else { panic!("expected Failed, got {outcome:?}") };
    assert!(tail.starts_with("check failed:"), "{tail}");
    assert!(tail.contains(&command) && tail.contains("(exit 2)"), "{tail}");
    assert!(tail.chars().count() <= 1600, "{} characters", tail.chars().count());
    assert!(tail.contains("ERROR: boom"), "the end of the output is kept: {tail}");
}

#[test]
fn third_failure_pauses() {
    let mut st = KernelState::new("s1", Size::Large);
    let failed = CheckOutcome::Failed { tail: "check failed: x (exit 1)".into() };
    assert_eq!(rounds(&mut st, failed.clone(), 3), failed);
    assert_eq!(st.check_round, 1);
    assert_eq!(rounds(&mut st, failed.clone(), 3), failed);
    assert_eq!(st.check_round, 2);
    match rounds(&mut st, failed, 3) {
        CheckOutcome::Pause { reason, text } => {
            assert_eq!(reason, PauseReason::CheckFailed);
            assert!(text.contains("check failed: x (exit 1)"), "the pause carries the failing output: {text}");
        }
        other => panic!("expected Pause, got {other:?}"),
    }
    assert_eq!(st.check_round, 3);
    let mut fresh = KernelState::new("s2", Size::Large);
    assert_eq!(rounds(&mut fresh, CheckOutcome::Passed, 3), CheckOutcome::Passed);
    assert_eq!(fresh.check_round, 0, "a pass does not count as a round");
}

#[tokio::test]
async fn no_declared_commands_passes_with_note() {
    let env = Env::new();
    let ((outcome, all), events) = in_turn(&env, json!({}), vec![], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Medium);
            let outcome = check_run(t, &st, &milestone("M1", &[])).await;
            (outcome, rows_of(t.db(), &st.session).unwrap())
        })
    })
    .await;
    assert_eq!(outcome, CheckOutcome::Passed);
    assert!(all.is_empty(), "no row without a command: {all:?}");
    let notes: Vec<&String> = events.iter().filter_map(|e| if let Event::StatusNote { key, text } = e { (key == "check").then_some(text) } else { None }).collect();
    assert_eq!(notes.len(), 1, "{events:?}");
    assert!(notes[0].contains("no check commands declared"), "{}", notes[0]);
}

#[tokio::test]
async fn refused_command_is_a_failed_round() {
    let env = Env::new();
    let command = say("blocked-marker", 0);
    let deny = FnHook::new("deny-marked", &[HookKind::PreTool], |ev| match ev {
        HookEvent::PreTool { tool, input, .. } if tool.as_str() == "shell" && input.to_string().contains("blocked-marker") => {
            HookReply { decision: Some(HookDecision::Deny), reason: Some("blocked by the test hook".into()), ..Default::default() }
        }
        _ => HookReply::default(),
    });
    let ((outcome, all, round), _) = in_turn(&env, json!({}), vec![deny], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let outcome = check_run(t, &st, &milestone("M1", &[command])).await;
            let all = rows_of(t.db(), &st.session).unwrap();
            let counted = rounds(&mut st, outcome.clone(), 3);
            assert_eq!(counted, outcome, "the first refused round is not yet a pause");
            (outcome, all, st.check_round)
        })
    })
    .await;
    let CheckOutcome::Failed { tail } = outcome else { panic!("expected Failed, got {outcome:?}") };
    assert!(tail.contains("blocked by the test hook"), "{tail}");
    assert!(all.is_empty(), "a refused command writes no row: {all:?}");
    assert_eq!(round, 1, "a refusal counts as a round");
}

#[tokio::test]
async fn policy_still_applies_to_declared_commands() {
    let env = Env::new();
    let init = Command::new("git").arg("-C").arg(&env.root).args(["init", "-q", "-b", "main"]).output().expect("git runs");
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    let marker = env.root.join(".git").join("marker.txt");
    let ((outcome, all), _) = in_turn(&env, json!({}), vec![], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = check_run(t, &st, &milestone("M1", &["echo x > .git/marker.txt".into()])).await;
            (outcome, rows_of(t.db(), &st.session).unwrap())
        })
    })
    .await;
    let CheckOutcome::Failed { tail } = outcome else { panic!("expected Failed, got {outcome:?}") };
    assert!(tail.contains(".git internals"), "the policy's reason is kept: {tail}");
    assert!(!marker.exists(), "the denied command did not run");
    assert!(all.is_empty(), "{all:?}");
}
