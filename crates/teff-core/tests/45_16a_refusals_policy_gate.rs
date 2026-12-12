//! Every refusal of the permission policy, the git rules, the hard gate and the override gate names the allowed next step.

#[path = "suite/policy_common/mod.rs"]
mod policy_common;

use std::sync::Arc;

use policy_common::{Harness, check, file, input, mcp, shell};
use serde_json::json;
use teff_core::hard_gate::{HardCx, refuse};
use teff_core::overrides::{OverrideGate, Refused, Resolution, RuleId, UserInputLog};
use teff_core::permission::{Permissions, Verdict};
use teff_core::policy::{McpDecider, McpSetting, Policy, ShellKind};
use teff_core::protocol::{PermissionMode, Role};
use teff_core::session::prepare_in;
use teff_core::tool::{Action, ActionKind};
use teff_store::{Db, TeffHome};

struct Deny;

impl McpDecider for Deny {
    fn decide(&self, _server: &str, _tool: &str) -> McpSetting {
        McpSetting::Deny
    }
}

/// One refused action: the text a model reads and the kind of decision that carried it.
struct Case {
    name: &'static str,
    text: String,
    decision: &'static str,
}

/// What the text said before the step was added.
enum Former {
    Exact(&'static str),
    Around(&'static str, &'static str),
}

const NO_USER: &str = "override unavailable (no user)";

fn denied(name: &'static str, verdict: Verdict) -> Case {
    match verdict {
        Verdict::Deny { reason } => Case { name, text: reason, decision: "deny" },
        other => panic!("{name}: expected a denial, got {other:?}"),
    }
}

fn hard(name: &'static str, command: &str) -> Case {
    let tmp = tempfile::tempdir().unwrap();
    let (root, teff_home, user_home) = (tmp.path().join("proj"), tmp.path().join("teff-home"), tmp.path().join("home"));
    for dir in [root.join(".teff"), teff_home.clone(), user_home.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let cx = HardCx { root: &root, teff_home: &teff_home, user_home: Some(&user_home), extra_roots: &[] };
    let mut action = Action::new(ActionKind::Shell, command);
    action.command = Some(command.into());
    let got = refuse(&action, ShellKind::Posix, &cx).unwrap_or_else(|| panic!("{name}: `{command}` is not refused"));
    let decision = match got.rule {
        "hard.system-path" => "hard.system-path",
        "hard.os-binary" => "hard.os-binary",
        "hard.catastrophic-delete" => "hard.catastrophic-delete",
        "hard.permissions-file" => "hard.permissions-file",
        other => panic!("{name}: rule {other}"),
    };
    Case { name, text: got.reason, decision }
}

/// A harness whose project says `git` in `workflow.json` and is on `branch`.
fn git_harness(git: serde_json::Value, branch: &str) -> Harness {
    let mut h = Harness::new();
    std::fs::write(h.root.join(".teff/workflow.json"), json!({"git": git}).to_string()).unwrap();
    std::fs::write(h.root.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    let prepared = prepare_in(TeffHome::at(h.home()), &h.root).unwrap();
    h.policy = Policy::from_prepared(&prepared);
    h.policy.set_lists(&[], &[], &["shell(*)"]);
    h
}

fn refused() -> Refused {
    Refused {
        rule: RuleId::GitPushKind,
        action: "git push origin x".into(),
        command: Some("git push origin x".into()),
        paths: vec![],
        detail: String::new(),
    }
}

fn gate(interactive: bool) -> (OverrideGate, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let gate = OverrideGate::new(Some(db), Arc::new(UserInputLog::new()));
    gate.set_interactive(interactive);
    (gate, dir)
}

/// The twelve refused actions of the unit, in a fixed order.
async fn cases() -> Vec<Case> {
    let inp = input();
    let mut out = Vec::new();

    let h = Harness::new();
    let target = file(ActionKind::Delete, h.outside.join("sib.txt"));
    out.push(denied("delete_outside_in_yolo", check(&h.policy, PermissionMode::Yolo, &[target], "write", &h.root, &inp).await));
    out.push(denied("destructive_git_in_yolo", check(&h.policy, PermissionMode::Yolo, &[shell("git push -f origin main")], "shell", &h.root, &inp).await));

    let h = Harness::new();
    h.policy.set_mcp_decider(Arc::new(Deny));
    out.push(denied("mcp_denied", check(&h.policy, PermissionMode::Manual, &[mcp("docs", "x")], "mcp", &h.root, &inp).await));

    let mut h = Harness::new();
    h.policy.set_lists(&["shell(rm *)"], &[], &[]);
    out.push(denied("deny_rule", check(&h.policy, PermissionMode::Yolo, &[shell("rm inside.txt")], "shell", &h.root, &inp).await));

    let h = git_harness(json!({"enabled": false, "push_kinds": {"unit": false}}), "u/W1/unit");
    out.push(denied("push_kind_off", check(&h.policy, PermissionMode::Auto, &[shell("git push")], "shell", &h.root, &inp).await));

    let h = git_harness(json!({"protect_default": true}), "main");
    out.push(denied("commit_on_default_branch", check(&h.policy, PermissionMode::Auto, &[shell("git commit -m x")], "shell", &h.root, &inp).await));

    out.push(hard("system_path", "echo x > /etc/hosts"));
    out.push(hard("os_binary", "sudo ls"));
    out.push(hard("catastrophic_delete", "rm -rf /"));
    out.push(hard("permissions_file", "echo x > .teff/permissions.toml"));

    let h = Harness::new();
    let err = h.policy.set_mode(PermissionMode::Yolo).expect_err("yolo is not confirmed in a fresh project");
    out.push(Case { name: "yolo_never_confirmed", text: err, decision: "error" });

    let (gate, _dir) = gate(false);
    match gate.resolve(&refused(), Role::Orchestrator, Some("s")).await {
        Resolution::Refuse { reason } => out.push(Case { name: "no_override_user", text: reason, decision: "refuse" }),
        other => panic!("no_override_user: {other:?}"),
    }
    out
}

fn former(name: &str) -> Former {
    match name {
        "delete_outside_in_yolo" => Former::Exact("outside project, yolo limit"),
        "destructive_git_in_yolo" => Former::Exact("force push, yolo limit"),
        "mcp_denied" => Former::Exact("mcp docs/x denied"),
        "deny_rule" => Former::Exact("deny rule shell(rm *)"),
        "push_kind_off" => Former::Exact("push of u/W1/unit refused: workflow.git.push_kinds.unit is false"),
        "commit_on_default_branch" => Former::Exact("commit on the default branch main is refused (workflow.git.protect_default)"),
        "system_path" => Former::Around("> /etc/hosts (system path ", ", hard gate)"),
        "os_binary" => Former::Exact("sudo (privilege escalation, hard gate)"),
        "catastrophic_delete" => Former::Exact("rm / (filesystem root, hard gate)"),
        "permissions_file" => Former::Exact("> .teff/permissions.toml (learned approvals file, hard gate)"),
        "yolo_never_confirmed" => Former::Around("yolo was never confirmed for ", ""),
        "no_override_user" => Former::Exact("override unavailable (no user)"),
        other => panic!("no former text for {other}"),
    }
}

fn split(case: &Case) -> (&str, &str) {
    case.text.split_once("; next: ").unwrap_or_else(|| panic!("{}: no `; next: ` in {:?}", case.name, case.text))
}

#[tokio::test]
async fn every_policy_refusal_ends_with_a_next_step() {
    let all = cases().await;
    assert_eq!(all.len(), 12);
    for case in &all {
        let (_, step) = split(case);
        assert!(!step.is_empty() && !step.contains('\n'), "{}: {:?}", case.name, case.text);
    }
}

#[tokio::test]
async fn the_reason_before_next_is_unchanged() {
    for case in &cases().await {
        let (reason, _) = split(case);
        match former(case.name) {
            Former::Exact(text) => assert_eq!(reason, text, "{}", case.name),
            Former::Around(start, end) => {
                assert!(reason.starts_with(start) && reason.ends_with(end) && reason.len() > start.len() + end.len(), "{}: {reason}", case.name);
            }
        }
    }
}

#[tokio::test]
async fn the_next_step_is_one_line() {
    for case in &cases().await {
        let (reason, step) = split(case);
        assert!(!reason.contains('\n') && !step.contains(['\n', '\r']), "{}: {:?}", case.name, case.text);
        assert!(step.chars().count() <= 160, "{}: the step is {} characters", case.name, step.chars().count());
        assert!(!step.ends_with('.') && !step.contains("; next:"), "{}: {step}", case.name);
    }
}

#[tokio::test]
async fn the_decisions_are_unchanged() {
    let got: Vec<(&str, &str)> = cases().await.iter().map(|c| (c.name, c.decision)).collect();
    assert_eq!(
        got,
        [
            ("delete_outside_in_yolo", "deny"),
            ("destructive_git_in_yolo", "deny"),
            ("mcp_denied", "deny"),
            ("deny_rule", "deny"),
            ("push_kind_off", "deny"),
            ("commit_on_default_branch", "deny"),
            ("system_path", "hard.system-path"),
            ("os_binary", "hard.os-binary"),
            ("catastrophic_delete", "hard.catastrophic-delete"),
            ("permissions_file", "hard.permissions-file"),
            ("yolo_never_confirmed", "error"),
            ("no_override_user", "refuse"),
        ]
    );
}

#[tokio::test]
async fn the_override_question_is_not_a_refusal() {
    let (gate, _dir) = gate(true);
    match gate.resolve(&refused(), Role::Orchestrator, Some("s")).await {
        Resolution::Ask { reason } => {
            assert!(reason.starts_with("override needed: ") && reason.ends_with("Allow this exact action once?"), "{reason}");
            assert!(!reason.contains("; next:"), "{reason}");
        }
        other => panic!("expected a question, got {other:?}"),
    }
}

#[tokio::test]
async fn no_user_text_is_exact() {
    let (gate, _dir) = gate(false);
    let got = gate.resolve(&refused(), Role::Orchestrator, Some("s")).await;
    assert_eq!(got, Resolution::Refuse { reason: format!("{NO_USER}; next: run it again in an interactive session") });
}
