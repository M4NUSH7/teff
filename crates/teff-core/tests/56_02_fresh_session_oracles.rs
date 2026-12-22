//! A session that opens before any source resolves still asks the decision model once one resolves.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use loop_common::{finish, run_turn, started};
use serde_json::json;
use teff_core::overrides::{OverrideGate, Refused, RuleId};
use teff_core::permission::{PermissionRequest, Permissions, Verdict};
use teff_core::policy::Policy;
use teff_core::protocol::{FrontEnd, PermissionMode, Role, SessionId};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::sot::{AssignItem, ItemKind, Keyword, SotState};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, text_reply};
use teff_core::tool::{Action, ActionKind};
use teff_store::TeffHome;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TYPED_OK: &str = include_str!("../../teff-provider/tests/fixtures/decisions/probe.json");
const COMMAND: &str = "gate-fixture-command";
const RISK_QUESTION: &str = "What risk does this command have?";
const KEYWORD_QUESTION: &str = "Which keyword belongs to this item?";
const INTENT_QUESTION: &str = "explicitly authorise exactly this action";

type Bodies = Arc<Mutex<Vec<String>>>;
type Held<T> = Arc<Mutex<Option<Arc<T>>>>;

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
    log.lock().unwrap().push(body);
    let out = format!(
        "HTTP/1.1 200 Canned\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{TYPED_OK}",
        TYPED_OK.len()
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

/// An open session after its first turn, with the parts the builder held.
struct Fresh {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    front: FrontEnd,
    handle: SessionHandle,
    session: SessionId,
    log: Bodies,
    policy: Arc<Policy>,
    sot: Arc<SotState>,
    overrides: Arc<OverrideGate>,
}

impl Fresh {
    async fn new(with_source: bool) -> Fresh {
        let (base, log) = server().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let home = TeffHome::at(tmp.path().join("home"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.root()).unwrap();
        // a source on this machine needs no key; without one, the named source has no model and no key
        let source = if with_source {
            format!("timeout_ms = 5000\n\n[providers.f7fake]\nbase_url = \"{base}\"\nformat = \"decisions\"\n\n[providers.f7fake.models.\"typesafe/jev-1.16\"]\n")
        } else {
            format!("\n[providers.f7fake]\nbase_url = \"{base}\"\nformat = \"chat_completions\"\nkey_env = \"TEFF_56_02_UNSET\"\n")
        };
        std::fs::write(
            home.config_toml(),
            format!("[permissions]\nmode = \"auto\"\nask = []\n\n[judge]\nmode = \"auto\"\nprovider = \"f7fake\"\n{source}"),
        )
        .unwrap();
        let prepared = prepare_in(home, &root).unwrap();
        let root = prepared.project.root.clone();

        let (policy, sot, overrides): (Held<Policy>, Held<SotState>, Held<OverrideGate>) = Default::default();
        let held = (policy.clone(), sot.clone(), overrides.clone());
        let options = SessionOptions {
            approvals: Approvals::DenyAll,
            builder: Some(Box::new(move |b| {
                *held.0.lock().unwrap() = b.get::<Policy>();
                *held.1.lock().unwrap() = b.get::<SotState>();
                *held.2.lock().unwrap() = b.get::<OverrideGate>();
                let replies = (0..8).map(|_| text_reply("ok")).collect();
                b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(replies)))));
                b.tools(Arc::new(EchoTools));
            })),
            ..Default::default()
        };
        let (mut front, handle) = open(prepared, options).unwrap();
        let (session, _) = started(&mut front).await;
        run_turn(&mut front, "hello").await;
        let policy = policy.lock().unwrap().take().expect("the policy");
        let sot = sot.lock().unwrap().take().expect("the sot state");
        let overrides = overrides.lock().unwrap().take().expect("the override gate");
        Fresh { _tmp: tmp, root, front, handle, session, log, policy, sot, overrides }
    }

    /// The policy's verdict on a shell command that the fixed rules cannot classify.
    async fn verdict(&self) -> Verdict {
        let mut action = Action::new(ActionKind::Shell, "classify only");
        action.command = Some(COMMAND.into());
        let input = json!({"command": COMMAND});
        let actions = [action];
        let request = PermissionRequest {
            tool: "shell",
            input: &input,
            actions: &actions,
            role: Role::Orchestrator,
            mode: PermissionMode::Auto,
            root: &self.root,
            write_set: None,
            hook: None,
        };
        self.policy.check(&request).await
    }

    /// The requests so far, after the session ended.
    async fn end(self) -> Vec<String> {
        let Fresh { front, handle, log, policy, sot, overrides, .. } = self;
        drop((policy, sot, overrides));
        finish(front, handle).await;
        log.lock().unwrap().clone()
    }
}

fn asked(bodies: &[String], question: &str) -> bool {
    bodies.iter().any(|body| body.contains(question))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_session_asks_the_shell_risk_question() {
    let fresh = Fresh::new(true).await;
    let verdict = fresh.verdict().await;
    let log = fresh.end().await;

    assert!(!log.is_empty(), "the source resolved: {log:?}");
    assert!(asked(&log, RISK_QUESTION), "the shell-risk question was asked: {verdict:?} {log:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_session_asks_the_keyword_question() {
    let fresh = Fresh::new(true).await;
    fresh
        .sot
        .update(|v| {
            v.add(Keyword { name: "BILLING".into(), description: "invoices and payments".into(), active: true, paths: Vec::new() })
        })
        .unwrap();
    let item = AssignItem {
        kind: ItemKind::Decision,
        reference: "d1".into(),
        path: None,
        text: "round invoice totals to cents".into(),
        symbols: Vec::new(),
    };
    fresh.sot.assign(&item).await;
    let log = fresh.end().await;

    assert!(!log.is_empty(), "the source resolved: {log:?}");
    assert!(asked(&log, KEYWORD_QUESTION), "the keyword question was asked: {log:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_session_asks_the_override_intent_question() {
    let fresh = Fresh::new(true).await;
    let command = "git push origin feature";
    let refused = Refused {
        rule: RuleId::GitPushNever,
        action: command.into(),
        command: Some(command.into()),
        paths: Vec::new(),
        detail: String::new(),
    };
    fresh.overrides.set_interactive(true);
    fresh.overrides.resolve(&refused, Role::Orchestrator, Some(&fresh.session.0)).await;
    let granted = fresh.overrides.grant_from_command(1, "please push the feature branch").await;
    let log = fresh.end().await;

    assert!(!log.is_empty(), "the source resolved: {log:?}");
    assert!(asked(&log, INTENT_QUESTION), "the override intent question was asked: {granted:?} {log:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_source_the_unclear_command_is_still_allowed() {
    let fresh = Fresh::new(false).await;
    let verdict = fresh.verdict().await;
    let log = fresh.end().await;

    assert!(matches!(verdict, Verdict::Allow { .. }), "{verdict:?}");
    assert!(log.is_empty(), "no request: {log:?}");
}
