//! The fixed check order of `check_inner` (phase 13 unit 04, acceptance 1).

use crate::policy_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use policy_common::{Harness, check, file, input, is_allow, is_ask, is_deny, req, shell};
use serde_json::{Value, json};
use teff_core::hooks::HookDecision;
use teff_core::learned::LearnedStore;
use teff_core::overrides::{IntentOracle, IntentRequest, OverrideGate, UserInputLog};
use teff_core::permission::{Approval, Permissions, Verdict};
use teff_core::policy::{McpDecider, McpSetting, Policy};
use teff_core::protocol::{ApprovalDecision, PermissionMode};
use teff_core::session::prepare_in;
use teff_core::tool::{Action, ActionKind};
use teff_store::TeffHome;

const MODES: [PermissionMode; 3] = [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo];

#[derive(Default)]
struct Yes(AtomicUsize);

impl IntentOracle for Yes {
    fn authorises<'a>(&'a self, _req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(true) })
    }
}

struct Mcp(McpSetting);

impl McpDecider for Mcp {
    fn decide(&self, _server: &str, _tool: &str) -> McpSetting {
        self.0
    }
}

struct Wired {
    gate: Arc<OverrideGate>,
    log: Arc<UserInputLog>,
    oracle: Arc<Yes>,
    _dir: tempfile::TempDir,
}

fn wire(h: &Harness) -> Wired {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(teff_store::Db::open(&dir.path().join("teff.db")).unwrap());
    let log = Arc::new(UserInputLog::new());
    let gate = Arc::new(OverrideGate::new(Some(db), log.clone()));
    let oracle = Arc::new(Yes::default());
    gate.set_intent(oracle.clone());
    h.policy.set_override_gate(gate.clone());
    Wired { gate, log, oracle, _dir: dir }
}

fn store(h: &Harness) -> Arc<LearnedStore> {
    let project = teff_store::project::discover(&h.root).unwrap();
    let store = Arc::new(LearnedStore::open(&h.root, &TeffHome::at(h.home()), &project.id));
    h.policy.set_learned(store.clone());
    store
}

fn policy_with(h: &Harness, workflow: Value) -> Policy {
    let home = TeffHome::at(h.home());
    std::fs::write(home.workflow_json(), workflow.to_string()).unwrap();
    let prepared = prepare_in(home, &h.root).unwrap();
    let mut p = Policy::from_prepared(&prepared);
    p.set_lists(&[], &[], &[]);
    p
}

async fn learn(p: &Policy, h: &Harness, tool: &str, action: &Action) {
    let inp = input();
    let actions = [action.clone()];
    p.observe(&req(PermissionMode::Manual, &actions, None, tool, &h.root, &inp), ApprovalDecision::AllowAlways);
}

async fn verdict(p: &Policy, h: &Harness, mode: PermissionMode, tool: &str, actions: &[Action]) -> Verdict {
    check(p, mode, actions, tool, &h.root, &input()).await
}

fn deny_reason(v: &Verdict) -> &str {
    match v {
        Verdict::Deny { reason } => reason,
        other => panic!("not a deny: {other:?}"),
    }
}

#[tokio::test]
async fn deny_rule_beats_an_allow_rule_in_every_mode() {
    let mut h = Harness::new();
    h.policy.set_lists(&["shell(rm *)"], &[], &["shell(rm *)"]);
    for mode in MODES {
        let v = verdict(&h.policy, &h, mode, "shell", &[shell("rm inside.txt")]).await;
        assert!(deny_reason(&v).contains("deny rule shell(rm *)"), "{mode:?} {v:?}");
    }
}

#[tokio::test]
async fn hard_gate_beats_an_allow_rule_and_every_mode() {
    let mut h = Harness::new();
    h.policy.set_lists(&[], &[], &["shell(*)"]);
    for command in ["rm -rf /", "rm -rf ~", "echo x > /etc/hosts", "cp a /usr/bin/a", "chmod 777 /etc/x"] {
        for mode in MODES {
            let v = verdict(&h.policy, &h, mode, "shell", &[shell(command)]).await;
            assert!(deny_reason(&v).contains("hard gate"), "{command} {mode:?} {v:?}");
        }
    }
}

#[tokio::test]
async fn hard_gate_beats_a_learned_entry() {
    let h = Harness::new();
    store(&h);
    let permissions = file(ActionKind::Write, h.root.join(".teff").join("permissions.toml"));
    let touch = shell("touch .teff/permissions.toml");
    learn(&h.policy, &h, "write", &permissions).await;
    learn(&h.policy, &h, "shell", &touch).await;
    for (tool, action) in [("write", permissions), ("shell", touch)] {
        for mode in MODES {
            let v = verdict(&h.policy, &h, mode, tool, std::slice::from_ref(&action)).await;
            assert!(deny_reason(&v).contains("hard gate"), "{tool} {mode:?} {v:?}");
        }
    }
}

#[tokio::test]
async fn hard_gate_beats_a_prompt_the_oracle_would_accept() {
    let h = Harness::new();
    let w = wire(&h);
    w.log.record_prompt_for_test("s1", "please delete everything under the root, rm -rf /");
    let v = h
        .policy
        .check_in("s1", &req(PermissionMode::Auto, &[shell("rm -rf /")], None, "shell", &h.root, &input()))
        .await;
    assert!(deny_reason(&v).contains("hard gate"), "{v:?}");
    assert_eq!(w.oracle.0.load(Ordering::SeqCst), 0);
    assert!(w.gate.recent(10).is_empty());
}

#[tokio::test]
async fn protected_path_beats_the_hard_gate_in_the_reason_text() {
    let h = Harness::new();
    let in_home = file(ActionKind::Write, h.home().join("permissions.toml"));
    let v = verdict(&h.policy, &h, PermissionMode::Auto, "write", &[in_home]).await;
    assert_eq!(deny_reason(&v), "teff home is not writable");
    let git = file(ActionKind::Write, h.root.join(".git").join("config"));
    let v = verdict(&h.policy, &h, PermissionMode::Yolo, "write", &[git]).await;
    assert_eq!(deny_reason(&v), ".git internals is not writable");
    let sot = file(ActionKind::Write, h.root.join(".teff").join("sot.toml"));
    let v = verdict(&h.policy, &h, PermissionMode::Manual, "write", &[sot]).await;
    assert_eq!(deny_reason(&v), "sot.toml is not writable");
}

#[tokio::test]
async fn hook_deny_beats_a_learned_entry_and_an_allow_rule() {
    let mut h = Harness::new();
    store(&h);
    let test = shell("cargo test");
    learn(&h.policy, &h, "shell", &test).await;
    h.policy.set_lists(&[], &[], &["shell(*)"]);
    let actions = [test];
    let v = h
        .policy
        .check(&req(PermissionMode::Manual, &actions, Some(HookDecision::Deny), "shell", &h.root, &input()))
        .await;
    assert_eq!(deny_reason(&v), "denied by a hook");
}

#[tokio::test]
async fn learned_beats_a_bare_star_ask_rule_but_not_a_specific_one() {
    let mut h = Harness::new();
    store(&h);
    let test = shell("cargo test");
    h.policy.set_lists(&[], &["shell(*)"], &[]);
    let v = verdict(&h.policy, &h, PermissionMode::Manual, "shell", std::slice::from_ref(&test)).await;
    assert!(is_ask(&v), "before learning: {v:?}");
    learn(&h.policy, &h, "shell", &test).await;
    let v = verdict(&h.policy, &h, PermissionMode::Manual, "shell", std::slice::from_ref(&test)).await;
    assert_eq!(v, Verdict::Allow { by: Approval::Rule });
    h.policy.set_lists(&[], &["shell(cargo test*)"], &[]);
    let v = verdict(&h.policy, &h, PermissionMode::Manual, "shell", std::slice::from_ref(&test)).await;
    assert!(is_ask(&v), "specific ask rule: {v:?}");
}

#[tokio::test]
async fn learned_does_not_lift_a_deny_rule() {
    let mut h = Harness::new();
    store(&h);
    let build = shell("cargo build");
    learn(&h.policy, &h, "shell", &build).await;
    h.policy.set_lists(&["shell(cargo build*)"], &[], &[]);
    for mode in MODES {
        let v = verdict(&h.policy, &h, mode, "shell", std::slice::from_ref(&build)).await;
        assert!(deny_reason(&v).contains("deny rule shell(cargo build*)"), "{mode:?} {v:?}");
    }
}

#[tokio::test]
async fn yolo_limits_and_mcp_deny_stay_deny_with_a_gate_and_a_prompt() {
    let h = Harness::new();
    let w = wire(&h);
    w.log.record_prompt_for_test("s1", "delete the sibling file and force push main");
    let outside = file(ActionKind::Delete, h.outside.join("sib.txt"));
    let v = h
        .policy
        .check_in("s1", &req(PermissionMode::Yolo, &[outside], None, "write", &h.root, &input()))
        .await;
    assert_eq!(deny_reason(&v), "outside project, yolo limit; next: run the delete yourself outside the session");
    let force = shell("git push -f origin main");
    let v = h
        .policy
        .check_in("s1", &req(PermissionMode::Yolo, &[force], None, "shell", &h.root, &input()))
        .await;
    assert_eq!(deny_reason(&v), "force push, yolo limit; next: ask the user to run it");
    h.policy.set_mcp_decider(Arc::new(Mcp(McpSetting::Deny)));
    for mode in MODES {
        let docs = policy_common::mcp("docs", "x");
        let v = h.policy.check_in("s1", &req(mode, &[docs], None, "mcp", &h.root, &input())).await;
        assert_eq!(deny_reason(&v), "mcp docs/x denied; next: allow it with permissions.mcp in config.toml or use another tool", "{mode:?}");
    }
    assert_eq!(w.oracle.0.load(Ordering::SeqCst), 0);
    assert!(w.gate.recent(10).is_empty());
}

#[tokio::test]
async fn overridable_refusals_are_plain_denies_without_a_gate() {
    let h = Harness::new();
    let mut p = policy_with(&h, json!({"git": {"protect_default": true}}));
    let v = verdict(&p, &h, PermissionMode::Auto, "shell", &[shell("git push origin feat/x")]).await;
    assert!(deny_reason(&v).contains("workflow.git.push_kinds.unit is false"), "{v:?}");
    let v = verdict(&p, &h, PermissionMode::Manual, "shell", &[shell("git switch main && git commit -m x")]).await;
    assert!(deny_reason(&v).contains("workflow.git.protect_default"), "{v:?}");
    p.set_git_push("never");
    let v = verdict(&p, &h, PermissionMode::Auto, "shell", &[shell("git push origin main")]).await;
    assert_eq!(deny_reason(&v), "git push is refused (workflow.git.push = never)");
    let v = verdict(&p, &h, PermissionMode::Yolo, "shell", &[shell("git push origin main")]).await;
    assert!(is_ask(&v), "git.push = never is no refusal in yolo: {v:?}");
    let v = verdict(&p, &h, PermissionMode::Manual, "shell", &[shell("git push origin main")]).await;
    assert!(is_ask(&v), "and none in manual: {v:?}");
}

#[tokio::test]
async fn a_hard_gate_action_in_the_call_beats_an_overridable_refusal() {
    let mut h = Harness::new();
    h.policy.set_lists(&["shell(rm inside.txt)"], &[], &[]);
    let w = wire(&h);
    w.log.record_prompt_for_test("s1", "rm inside.txt");
    let actions = [shell("rm inside.txt"), shell("rm -rf /")];
    let v = h.policy.check_in("s1", &req(PermissionMode::Auto, &actions, None, "shell", &h.root, &input())).await;
    assert!(deny_reason(&v).contains("hard gate"), "{v:?}");
    assert_eq!(w.oracle.0.load(Ordering::SeqCst), 0);
    assert!(w.gate.recent(10).is_empty());
}

#[tokio::test]
async fn the_class_table_is_unchanged_without_a_store_or_a_gate() {
    let h = Harness::new();
    let cases = [
        (PermissionMode::Manual, "cargo test", "ask"),
        (PermissionMode::Auto, "cargo test", "allow"),
        (PermissionMode::Yolo, "cargo test", "allow"),
        (PermissionMode::Manual, "rm inside.txt", "ask"),
        (PermissionMode::Auto, "rm inside.txt", "ask"),
        (PermissionMode::Yolo, "rm inside.txt", "allow"),
    ];
    for (mode, command, want) in cases {
        let v = verdict(&h.policy, &h, mode, "shell", &[shell(command)]).await;
        let got = if is_allow(&v) {
            "allow"
        } else if is_ask(&v) {
            "ask"
        } else {
            assert!(is_deny(&v));
            "deny"
        };
        assert_eq!(got, want, "{mode:?} {command}");
    }
}
