//! Judge choice questions: options carry descriptions, and a low-confidence request type yields to the rule score.

use crate::loop_common;
use crate::workflow_kit as kit;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kit::{Ask, open, unsure};
use loop_common::*;
use teff_core::context::{TurnInfo, TurnPart};
use teff_core::gate::oracles::{AskerDepth, AskerRisk};
use teff_core::git::kind;
use teff_core::plan_gate::{Depth, DepthOracle, DepthSource, PlanGate};
use teff_core::policy::RiskOracle;
use teff_core::protocol::Role;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::ask::{Asker, Use};
use teff_gate::plan::Plan;
use teff_gate::protocol::{Answer, Decoded};

fn answering(index: usize, p: f32) -> Asker {
    Asker::scripted(Arc::new(move |_, _, qs| {
        let mut probabilities = vec![0.05; qs[0].options.len()];
        probabilities[index] = p;
        vec![Answer {
            decoded: Decoded::Choice(index),
            probabilities,
            checkpoint: "fixture".into(),
            cached: false,
        }]
    }))
}

/// Opens an engine whose plan gate asks `asker` the request-type question, and renders the turn.
async fn depth_with(asker: Asker, prompt: &str) -> (Depth, DepthSource) {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\njudge_wait_ms=2000\n").unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let asker = Arc::new(asker);
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            let gate = b.get::<PlanGate>().unwrap();
            gate.set_depth_oracle(Arc::new(AskerDepth::new(asker)));
            send.send(gate).unwrap();
        },
    );
    let gate = recv.recv().unwrap();
    let (session, _) = started(&mut front).await;
    let info = TurnInfo {
        session: session.clone(),
        turn: 1,
        role: Role::Orchestrator,
        prompt: prompt.into(),
        context_used: 0.0,
        write_set: false,
    };
    gate.render(&info).await;
    let d = gate.decision(&session, 1).unwrap();
    finish(front, handle).await;
    (d.depth, d.source)
}

#[tokio::test]
async fn a_low_confidence_request_type_uses_the_rule_score() {
    // `fix` answered at 0.50 maps to steps today; below the minimum the rule depth (line) decides.
    let (depth, source) = depth_with(answering(3, 0.50), "fix the typo in README.md").await;
    assert_eq!((depth, source), (Depth::Line, DepthSource::Rule));
}

#[tokio::test]
async fn a_confident_request_type_picks_the_depth() {
    let (depth, source) = depth_with(answering(2, 0.80), "fix the typo in README.md").await;
    assert_eq!((depth, source), (Depth::Steps, DepthSource::Judge));
}

type SeenOptions = Arc<Mutex<Vec<(Use, Vec<String>)>>>;

#[tokio::test]
async fn choice_options_carry_descriptions() {
    let seen: SeenOptions = Arc::default();
    let log = seen.clone();
    let asker = Arc::new(Asker::scripted(Arc::new(move |use_, _, qs| {
        log.lock().unwrap().push((use_, qs[0].options.clone()));
        vec![teff_gate::ask::unknown(qs[0].options.len())]
    })));
    AskerDepth::new(asker.clone()).classify("prompt: hello");
    AskerRisk(asker.clone()).shell_risk("ls").await;
    kind::decide(Some(&asker), &Plan { decisions: Vec::new(), understanding: "add a flag".into(), tasks: vec![] });
    let seen = seen.lock().unwrap();
    for use_ in [Use::NeedsPlan, Use::ShellRisk, Use::GitKind] {
        let options = &seen.iter().find(|(u, _)| *u == use_).expect("asked").1;
        assert!(options.len() >= 3);
        assert!(options.iter().all(|o| o.contains(": ")), "{use_:?}: {options:?}");
    }
}

#[tokio::test]
async fn the_pipeline_asks_the_request_type_once() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[plan]\njudge_wait_ms=2000\n[permissions]\nmode='auto'\nask=[]\n",
    )
    .unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let prompt = "fix the typo in README.md";
    // The warm-up asks about "hello"; only the request's own card counts.
    let ask: Ask = Arc::new(move |use_, card, _| {
        if use_ == Use::NeedsPlan && card.text.contains(prompt) {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        unsure()
    });
    let provider = ScriptedProvider::new(vec![kit::done("ok")]);
    let o = open(&env.home(), &env.root, provider, ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, prompt).await;
    finish(front, handle).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}
