//! The W10 fix pass: one test per review finding that changed code (findings 1-9).

use crate::loop_common;
use crate::policy_common;
use crate::subagents_kit as kit;
use crate::workflow_kit as wk;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kit::*;
use loop_common::*;
use policy_common::{Harness, check, input, is_allow, is_ask};
use serde_json::json;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow, rules};
use teff_core::judge_remote::RemoteJudge;
use teff_core::plan_gate::*;
use teff_core::protocol::{Event, PermissionMode, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{Action, ActionKind};
use teff_gate::ask::{Asker, Use};
use teff_gate::evidence::PlanEvidence;
use teff_gate::judge::{Judge, JudgeError, JudgeRequest};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateConfig, plan_gate};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_provider::Secret;
use teff_provider::catalogue::Catalogue;

fn plan_ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        _ => unsure(),
    })
}

/// A wait ends after the time the pipeline tests allow a turn.
async fn bounded<T>(wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), wait).await.expect("the turn ended")
}

async fn planned(env: &Env, script: ScriptedProvider) -> Vec<Event> {
    configure(&env.home(), "auto", "", Some(json!({"agents": {"message_timeout_s": 0}})));
    let o = open(&env.home(), &env.root, Fleet::single(script), plan_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    events
}

fn init_git(root: &Path) {
    std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "base"]);
}

fn roles(events: &[Event]) -> Vec<Role> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::SubagentStarted { role, .. } => Some(*role),
            _ => None,
        })
        .collect()
}

fn found(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn reviewer_errors(replies: &mut Vec<Vec<teff_provider::StreamEvent>>, times: usize) {
    for round in 0..times {
        for i in 0..8 {
            replies.push(tool_reply("", &[(&format!("r{round}-{i}"), "read", json!({"path": "missing.txt"}))]));
        }
    }
}

// Fails today: with a failed check beside the reviewer error, `!reviewer_error` is false and no implementor runs.
#[tokio::test]
async fn a_reviewer_error_beside_a_failed_check_still_gets_the_fix_attempt() {
    let env = Env::new();
    std::fs::write(env.root.join("a.txt"), "a\n").unwrap();
    init_git(&env.root);
    let mut task = wk::task("T1", &["a.txt"]);
    task["verification"] = json!(["git rev-parse --verify nosuchref"]);
    let mut replies = vec![
        wk::plan_call("p", "change a", vec![task]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
    ];
    reviewer_errors(&mut replies, 2);
    replies.push(text_reply(&worker_ret(&["a.txt"], "fixed a")));
    replies.push(text_reply(&reviewer_ret(true, &[])));
    let events = bounded(planned(&env, ScriptedProvider::new(replies))).await;
    assert!(roles(&events).contains(&Role::Implementor), "the writer's fault got its fix attempt: {:?}", roles(&events));
}

// Fails today: the oracle's Line answer cannot lower a Steps rule score (`advice >= depth`).
#[tokio::test]
async fn a_confident_question_answer_lowers_the_depth() {
    struct Oracle;
    impl DepthOracle for Oracle {
        fn classify(&self, _card: &str) -> DepthAnswer {
            DepthAnswer { need: Some(Need::Question), p: Some(0.9), checkpoint: "fixture".into(), cached: true }
        }
        fn warm(&self) {}
    }
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\njudge_wait_ms=2000\n").unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        let gate = b.get::<PlanGate>().unwrap();
        gate.set_depth_oracle(Arc::new(Oracle));
        send.send(gate).unwrap();
    });
    let gate = recv.recv().unwrap();
    let (session, _) = started(&mut front).await;
    let prompt = "update src/auth/session.rs to rotate tokens";
    let depth = tokio::time::timeout(Duration::from_secs(10), gate.depth_for(&session, 1, prompt)).await.expect("decided");
    let d = gate.decision(&session, 1).unwrap();
    assert_eq!((depth, d.source), (Depth::Line, DepthSource::Laya), "rule score {}", d.rule.score);
    finish(front, handle).await;
}

// Fails today: a rejection with no issues is turned into an approval, so no fix attempt runs.
#[tokio::test]
async fn a_rejection_with_no_issues_stays_a_rejection() {
    let env = Env::new();
    std::fs::write(env.root.join("a.txt"), "a\n").unwrap();
    init_git(&env.root);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[])),
        text_reply(&worker_ret(&["a.txt"], "fixed a")),
        text_reply(&reviewer_ret(false, &[])),
    ]);
    let events = bounded(planned(&env, script)).await;
    assert!(roles(&events).contains(&Role::Implementor), "the rejection cost a fix attempt: {:?}", roles(&events));
}

// Fails today: a verification that redirects its output is dropped as output-only.
#[tokio::test]
async fn a_verification_that_redirects_output_is_not_dropped() {
    let env = Env::new();
    std::fs::write(env.root.join("a.txt"), "a\n").unwrap();
    init_git(&env.root);
    let mut task = wk::task("T1", &["a.txt"]);
    task["verification"] = json!(["git --version >/dev/null"]);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = bounded(planned(&env, script)).await;
    let all = found(&events);
    assert!(!all.iter().any(|t| t.contains("dropped verification")), "{all:?}");
}

// Fails today: a path that exists but is not a file is listed to the reviewer as removed.
#[tokio::test]
async fn a_directory_is_not_listed_to_the_reviewer_as_removed() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join("sub")).unwrap();
    init_git(&env.root);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "add sub", vec![wk::task("T1", &["sub"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["sub"], "added sub")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    bounded(planned(&env, script)).await;
    let brief = rows(&env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'reviewer-1'")[0][0].clone();
    assert!(!brief.contains("removed: sub"), "{brief}");
}

// Fails today: every spawn is WriteIn whatever write set it asks for, so Auto allows it.
#[tokio::test]
async fn a_spawn_with_a_write_path_outside_the_project_asks_in_auto() {
    let h = Harness::new();
    let i = input();
    let mut out = Action::new(ActionKind::Other, "spawn 1 agents");
    out.paths = vec![h.outside.join("x.rs")];
    let v = check(&h.policy, PermissionMode::Auto, &[out], "spawn", &h.root, &i).await;
    assert!(is_ask(&v), "outside write set: {v:?}");
    let mut inside = Action::new(ActionKind::Other, "spawn 1 agents");
    inside.paths = vec![h.root.join("src/x.rs")];
    let v = check(&h.policy, PermissionMode::Auto, &[inside], "spawn", &h.root, &i).await;
    assert!(is_allow(&v), "inside write set: {v:?}");
}

// Fails today: the spawn tool puts no paths in its action, so the classifier sees WriteIn and Auto allows it.
#[tokio::test]
async fn a_spawn_tool_call_with_an_outside_write_set_asks_in_auto() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]
enforce=false
[permissions]
mode='auto'
").unwrap();
    let args = json!({"agents": [{"role": "worker", "goal": "write it", "context": [], "write_set": ["../w10-outside.txt"]}]});
    let script = ScriptedProvider::new(vec![tool_reply("", &[("s1", "spawn", args)]), text_reply("stopped")]);
    let o = open(&env.home(), &env.root, Fleet::single(script), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = bounded(run_turn(&mut front, "write the file")).await;
    finish(front, handle).await;
    let asked = events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. } | Event::Denied { .. }));
    assert!(asked, "an outside write_set must not run unasked in Auto: {events:?}");
}

// Fails today: the merged card is recorded under one use, so the scope answer lands under Coverage.
#[test]
fn a_merged_card_records_each_answer_under_its_own_use() {
    struct Sink(std::sync::Mutex<Vec<(Use, String)>>);
    impl teff_gate::ask::AnswerSink for Sink {
        fn record(&self, use_: Use, _card: &Card, q: &Question, _a: &Answer) {
            self.0.lock().unwrap().push((use_, q.text.clone()));
        }
    }
    let sink = Arc::new(Sink(std::sync::Mutex::new(Vec::new())));
    let calls = Arc::new(std::sync::Mutex::new(0usize));
    let seen = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        *seen.lock().unwrap() += 1;
        qs.iter()
            .map(|_| Answer { probabilities: vec![1.0], decoded: Decoded::Noul(true), checkpoint: "fixture".into(), cached: false })
            .collect()
    }))
    .with_sink(sink.clone());
    let task = TaskPlan {
        id: "T1".into(),
        title: "update component".into(),
        steps: vec!["update component".into()],
        write_set: vec!["src/new.rs".into()],
        verification: vec!["cargo test".into()],
        requirements: vec!["it rotates tokens".into()],
        ..Default::default()
    };
    let ev = PlanEvidence {
        request: "a component".into(),
        plan: Plan { decisions: Vec::new(), understanding: "a component".into(), tasks: vec![task] },
        checks_configured: true,
        ..Default::default()
    };
    plan_gate(&ev, &GateConfig::default(), Attempt::default(), &ask);
    let rows = sink.0.lock().unwrap().clone();
    let scope: Vec<_> = rows.iter().filter(|(u, _)| *u == Use::Scope).collect();
    let coverage: Vec<_> = rows.iter().filter(|(u, _)| *u == Use::Coverage).collect();
    assert_eq!((scope.len(), coverage.len(), *calls.lock().unwrap()), (1, 1, 1), "{rows:?}");
    assert!(scope[0].1.contains("proportionate"), "{rows:?}");
}

// Fails today: the pace wait runs for 60 s (rpm 1) before the ask is sent, past its 200 ms timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pace_wait_past_the_ask_timeout_returns_a_timeout_without_sending() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let cat: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"w10pace","name":"Pace","base_url":base,"key_env":[],"format":"chat_completions","local":true,
        "models":[{"id":"m","context":8000,"max_output":100,"price":{"input":2.0,"output":4.0}}]
    }]}))
    .unwrap();
    let mut config = Config::default();
    config.local.judge_timeout_ms = 200;
    config.providers.entry("w10pace".into()).or_default().rpm = Some(1);
    let settings = Settings {
        config,
        workflow: serde_json::from_value::<Workflow>(json!({"roles":{"judge":["w10pace/m"]}})).unwrap(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: vec![],
    };
    let judge = Arc::new(
        RemoteJudge::from_parts(&settings, tokio::runtime::Handle::current(), &cat, &|_| Some(Secret::new("k"))).unwrap(),
    );
    // The first start takes the slot; the next is due in 60 s.
    teff_provider::pace::wait("w10pace", Some(1)).await;
    let started = Instant::now();
    let worker = judge.clone();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let card = Card { text: "card".into() };
            let qs = vec![Question { kind: Kind::Noul, text: "Is it safe?".into(), options: vec!["unsafe".into(), "safe".into()] }];
            let req = JudgeRequest { use_: Use::Scope, card: &card, questions: &qs, context: None };
            worker.ask_batch(&[req])
        }),
    )
    .await
    .expect("the ask ended within its bounded wait")
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(result[0].as_ref().err(), Some(&JudgeError::Timeout));
    assert!(listener.accept().is_err(), "nothing was sent");
}

// Fails today: the scope-only card (no requirements) is asked and recorded under Coverage.
#[test]
fn a_scope_only_card_is_asked_under_scope() {
    let uses = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = uses.clone();
    let ask = Asker::scripted(Arc::new(move |use_, _, qs| {
        log.lock().unwrap().push(use_);
        qs.iter()
            .map(|_| Answer { probabilities: vec![1.0], decoded: Decoded::Noul(true), checkpoint: "fixture".into(), cached: false })
            .collect()
    }));
    let task = TaskPlan {
        id: "T1".into(),
        title: "update component".into(),
        steps: vec!["update component".into()],
        write_set: vec!["src/new.rs".into()],
        verification: vec!["cargo test".into()],
        ..Default::default()
    };
    let ev = PlanEvidence {
        request: "a component".into(),
        plan: Plan { decisions: Vec::new(), understanding: "a component".into(), tasks: vec![task] },
        checks_configured: true,
        ..Default::default()
    };
    plan_gate(&ev, &GateConfig::default(), Attempt::default(), &ask);
    assert_eq!(*uses.lock().unwrap(), [Use::Scope]);
}

// Fails today: no rule covers `providers.*.rpm`, so no bound applies to it.
#[test]
fn the_provider_rpm_key_has_a_range_rule() {
    assert!(rules::rule("providers.openrouter.rpm").is_some());
    assert!(rules::check("providers.openrouter.rpm", &json!(5)).is_ok());
    assert!(rules::check("providers.openrouter.rpm", &json!(-1)).is_err());
    assert!(rules::check("providers.openrouter.rpm", &json!("5")).is_err());
    assert!(rules::check("providers.openrouter.rpm", &json!(10_001)).is_err());
}
