//! With the kernel on, the first prompt of a fresh home asks the request-type question and the run starts `Large`.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::sync::{Arc, Mutex};

use loop_common::{finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::kernel::types::{KernelState, Size};
use teff_core::plan_gate::{NEEDS_PLAN_QUESTION, PlanGate};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, text_reply};
use teff_store::{Db, TeffHome};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TYPED_OK: &str = include_str!("../../teff-provider/tests/fixtures/decisions/probe.json");
const PROMPT: &str = "add a csv export command to the report tool";

type Bodies = Arc<Mutex<Vec<String>>>;

/// The reply of one request: a feature answer to the request-type question, else the probe's answer.
fn reply(body: &str) -> String {
    let request: Value = serde_json::from_str(body).unwrap_or_default();
    let Some(questions) = request["questions"].as_object() else {
        return TYPED_OK.to_string();
    };
    for (name, question) in questions {
        if question["instructions"] != NEEDS_PLAN_QUESTION {
            continue;
        }
        let Some(criteria) = question["criteria"].as_object() else {
            continue;
        };
        let probabilities: serde_json::Map<String, Value> = criteria
            .keys()
            .map(|label| (label.clone(), json!(if label.starts_with("2_") { 0.91 } else { 0.03 })))
            .collect();
        let mut answers = serde_json::Map::new();
        answers.insert(name.clone(), json!({"type": "choice", "probabilities": probabilities}));
        return json!({"model": "judge", "answers": answers}).to_string();
    }
    TYPED_OK.to_string()
}

async fn handle(mut socket: TcpStream, log: Bodies) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let length: usize = head
        .split("\r\n")
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + length {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    let answer = reply(&body);
    log.lock().unwrap().push(body);
    let out = format!(
        "HTTP/1.1 200 Canned\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
        answer.len()
    );
    let _ = socket.write_all(out.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn server() -> (String, Bodies) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let log = Bodies::default();
    let kept = log.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(handle(socket, kept.clone()));
        }
    });
    (base, log)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_prompt_starts_a_feature_request_as_large() {
    let (base, log) = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let home = TeffHome::at(tmp.path().join("home"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    // a source on this machine needs no key, so no real key is read for it
    std::fs::write(
        home.config_toml(),
        format!(
            "[judge]\nmode = \"auto\"\nprovider = \"f7fake\"\ntimeout_ms = 5000\n\n[providers.f7fake]\nbase_url = \"{base}\"\nformat = \"decisions\"\n\n[providers.f7fake.models.\"typesafe/jev-1.16\"]\n"
        ),
    )
    .unwrap();
    let mut prepared = prepare_in(home, &root).unwrap();
    prepared.settings.workflow.kernel.enabled = true;
    prepared.settings.workflow.kernel.escalate = "off".into();
    prepared.settings.config.plan.judge_wait_ms = 10_000;
    let memory = prepared.paths.memory_db();

    let gate: Arc<Mutex<Option<Arc<PlanGate>>>> = Arc::default();
    let held = gate.clone();
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            *held.lock().unwrap() = b.get::<PlanGate>();
            let replies = (0..8).map(|_| text_reply("ok")).collect();
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(replies)))));
            b.tools(Arc::new(EchoTools));
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, PROMPT).await;

    let gate = gate.lock().unwrap().take().expect("the plan gate");
    let decision = gate.decision(&session, 1).expect("the depth of turn 1");
    drop(gate);
    finish(front, handle).await;

    let asked = log.lock().unwrap().iter().any(|body| body.contains(NEEDS_PLAN_QUESTION) && body.contains(PROMPT));
    assert!(asked, "the request-type question was asked for the first prompt: {:?}", log.lock().unwrap());
    assert_eq!(decision.judge.and_then(|answer| answer.p).map(|p| (p * 100.0).round()), Some(91.0));
    let db = Db::open(&memory).unwrap();
    let state = KernelState::load(&db, &session.0).unwrap().expect("a kernel run");
    assert_eq!(state.size, Size::Large);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_source_the_depth_decision_has_no_judge_answer() {
    let (base, log) = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let home = TeffHome::at(tmp.path().join("home"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    // the named source has no decision model and no key, so nothing resolves
    std::fs::write(
        home.config_toml(),
        format!("[judge]\nmode = \"auto\"\nprovider = \"f7fake\"\n\n[providers.f7fake]\nbase_url = \"{base}\"\nformat = \"chat_completions\"\nkey_env = \"TEFF_55_17_UNSET\"\n"),
    )
    .unwrap();
    let mut prepared = prepare_in(home, &root).unwrap();
    prepared.settings.workflow.kernel.enabled = true;
    prepared.settings.workflow.kernel.escalate = "off".into();
    prepared.settings.config.plan.judge_wait_ms = 10_000;

    let gate: Arc<Mutex<Option<Arc<PlanGate>>>> = Arc::default();
    let held = gate.clone();
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            *held.lock().unwrap() = b.get::<PlanGate>();
            let replies = (0..8).map(|_| text_reply("ok")).collect();
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(replies)))));
            b.tools(Arc::new(EchoTools));
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, PROMPT).await;

    let gate = gate.lock().unwrap().take().expect("the plan gate");
    let decision = gate.decision(&session, 1).expect("the depth of turn 1");
    drop(gate);
    finish(front, handle).await;

    assert!(decision.judge.is_none(), "no judge answer: {:?}", decision.judge);
    assert!(log.lock().unwrap().is_empty(), "no request: {:?}", log.lock().unwrap());
}
