//! Decision procedure steps 1–8.

use crate::policy_common;

use std::sync::Arc;

use futures_util::future::BoxFuture;
use policy_common::{Harness, check, file, input, is_allow, is_ask, is_deny, req, shell};
use teff_core::hooks::HookDecision;
use teff_core::permission::{Approval, Permissions, Verdict};
use teff_core::policy::{Risk, RiskOracle};
use teff_core::protocol::PermissionMode;
use teff_core::tool::ActionKind;

struct Oracle(Option<Risk>);

#[tokio::test]
async fn repo_and_ci_operation_defaults() {
    let h = Harness::new();
    let inp = input();
    for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        for (kind, operation, ask) in [
            (ActionKind::Repo, "open_pr", true),
            (ActionKind::Repo, "status", false),
            (ActionKind::Ci, "trigger", true),
            (ActionKind::Ci, "status", false),
        ] {
            let mut action = teff_core::tool::Action::new(kind, operation);
            action.tool = Some(operation.into());
            let verdict = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                check(&h.policy, mode, &[action], "workflow", &h.root, &inp),
            ).await.unwrap();
            assert_eq!(is_ask(&verdict), ask, "{kind:?}({operation}): {verdict:?}");
            assert_eq!(is_allow(&verdict), !ask, "{kind:?}({operation}): {verdict:?}");
        }
    }
}

#[tokio::test]
async fn repo_and_ci_rules_match_operations_and_keep_kinds_separate() {
    let mut h = Harness::new();
    let inp = input();
    h.policy.set_lists(&["repo(status)"], &["ci(status)"], &["repo(open_pr)", "ci(trig*)"]);
    for (kind, operation, expected) in [
        (ActionKind::Repo, "open_pr", "allow"),
        (ActionKind::Repo, "status", "deny"),
        (ActionKind::Ci, "trigger", "allow"),
        (ActionKind::Ci, "status", "ask"),
        (ActionKind::Ci, "open_pr", "ask"),
    ] {
        let mut action = teff_core::tool::Action::new(kind, operation);
        action.tool = Some(operation.into());
        let verdict = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check(&h.policy, PermissionMode::Manual, &[action], "workflow", &h.root, &inp),
        ).await.unwrap();
        let matched = match expected {
            "allow" => is_allow(&verdict),
            "deny" => is_deny(&verdict),
            _ => is_ask(&verdict),
        };
        assert!(matched, "{kind:?}({operation}): {verdict:?}");
    }
}
impl RiskOracle for Oracle {
    fn shell_risk<'a>(&'a self, _command: &'a str) -> BoxFuture<'a, Option<Risk>> {
        let v = self.0;
        Box::pin(async move { v })
    }
}

#[tokio::test]
async fn deny_rule_beats_yolo() {
    let mut h = Harness::new();
    h.policy.set_lists(&["shell(rm *)"], &[], &[]);
    let inp = input();
    let v = check(
        &h.policy,
        PermissionMode::Yolo,
        &[shell("rm inside.txt")],
        "shell",
        &h.root,
        &inp,
    )
    .await;
    match v {
        Verdict::Deny { reason } => assert!(reason.contains("deny rule"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn hook_deny() {
    let h = Harness::new();
    let inp = input();
    let actions = [shell("echo hi")];
    let v = h
        .policy
        .check(&req(
            PermissionMode::Yolo,
            &actions,
            Some(HookDecision::Deny),
            "shell",
            &h.root,
            &inp,
        ))
        .await;
    assert!(is_deny(&v), "{v:?}");
}

#[tokio::test]
async fn never_cells_yolo() {
    let h = Harness::new();
    let inp = input();
    let v = check(
        &h.policy,
        PermissionMode::Yolo,
        &[file(ActionKind::Delete, h.outside.join("sib.txt"))],
        "write",
        &h.root,
        &inp,
    )
    .await;
    match v {
        Verdict::Deny { reason } => assert_eq!(reason, "outside project, yolo limit; next: run the delete yourself outside the session"),
        other => panic!("{other:?}"),
    }
}

async fn yolo_reason(h: &Harness, command: &str) -> String {
    let inp = input();
    match check(&h.policy, PermissionMode::Yolo, &[shell(command)], "shell", &h.root, &inp).await {
        Verdict::Deny { reason } => reason,
        other => panic!("{command}: {other:?}"),
    }
}

/// The reason is the reason alone: the transcript puts it after the command, so it must not
/// repeat the command.
#[tokio::test]
async fn yolo_limit_reason_does_not_repeat_the_target() {
    let h = Harness::new();
    let outside = h.outside.join("sib.txt");
    let command = format!("rm {}", outside.display());
    assert_eq!(yolo_reason(&h, &command).await, "outside project, yolo limit; next: run the delete yourself outside the session");
}

#[tokio::test]
async fn git_destructive_reason_names_what_the_command_does() {
    let h = Harness::new();
    for (command, label) in [
        ("git push -f origin main", "force push"),
        ("git push --force-with-lease", "force push"),
        ("git push origin --delete old", "branch deletion"),
        ("git push origin :old", "branch deletion"),
        ("git branch -D old", "branch deletion"),
        ("git rebase main", "history rewrite"),
        ("git commit --amend", "history rewrite"),
        ("git filter-branch --all", "history rewrite"),
    ] {
        assert_eq!(yolo_reason(&h, command).await, format!("{label}, yolo limit; next: ask the user to run it"), "{command}");
    }
}

/// A protected target is refused in every mode, with the reason alone.
#[tokio::test]
async fn protected_path_reason_does_not_repeat_the_target() {
    let h = Harness::new();
    let inp = input();
    let git = h.root.join(".git").join("config");
    for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        let v = check(&h.policy, mode, &[file(ActionKind::Write, git.clone())], "write", &h.root, &inp).await;
        match v {
            Verdict::Deny { reason } => assert_eq!(reason, ".git internals is not writable"),
            other => panic!("{mode:?}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn ask_allow_lists_manual_only() {
    let mut h = Harness::new();
    h.policy.set_lists(&[], &[], &["shell(echo *)"]);
    let inp = input();
    let v = check(&h.policy, PermissionMode::Manual, &[shell("echo hi")], "shell", &h.root, &inp).await;
    match v {
        Verdict::Allow { by } => assert_eq!(by, Approval::Rule),
        other => panic!("{other:?}"),
    }
    h.policy.set_lists(&[], &["shell(*)"], &[]);
    let v = check(&h.policy, PermissionMode::Auto, &[shell("echo hi")], "shell", &h.root, &inp).await;
    assert!(is_allow(&v), "auto ignores ask list: {v:?}");
    let v = check(&h.policy, PermissionMode::Auto, &[shell("rm inside.txt")], "shell", &h.root, &inp).await;
    assert!(is_ask(&v), "auto still asks for delete: {v:?}");
}

#[tokio::test]
async fn remember_allows_next_identical_call_in_manual() {
    let h = Harness::new();
    let inp = input();
    let actions = [shell("cargo test")];
    let r = req(PermissionMode::Manual, &actions, None, "shell", &h.root, &inp);
    let first = h.policy.check(&r).await;
    assert!(is_ask(&first), "{first:?}");
    h.policy.remember(&r);
    let second = h.policy.check(&r).await;
    match second {
        Verdict::Allow { by } => assert_eq!(by, Approval::Rule),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn hook_ask_raises() {
    let h = Harness::new();
    let inp = input();
    let actions = [shell("echo hi")];
    let v = h
        .policy
        .check(&req(
            PermissionMode::Yolo,
            &actions,
            Some(HookDecision::Ask),
            "shell",
            &h.root,
            &inp,
        ))
        .await;
    assert!(is_ask(&v), "{v:?}");
}

#[tokio::test]
async fn action_ask_yolo_inside_ignored_outside_honoured() {
    let h = Harness::new();
    let inp = input();
    let mut inside = file(ActionKind::Write, h.inside());
    inside.ask = Some("tool asks".into());
    let v = check(&h.policy, PermissionMode::Yolo, &[inside], "write", &h.root, &inp).await;
    assert!(is_allow(&v), "yolo inside ignores Action::ask: {v:?}");

    let mut outside = file(ActionKind::Write, h.outside.join("sib.txt"));
    outside.ask = Some("tool asks".into());
    let v = check(&h.policy, PermissionMode::Yolo, &[outside], "write", &h.root, &inp).await;
    assert!(is_ask(&v), "yolo outside honours Action::ask: {v:?}");

    let mut inside_m = file(ActionKind::Write, h.inside());
    inside_m.ask = Some("tool asks".into());
    let v = check(&h.policy, PermissionMode::Manual, &[inside_m], "write", &h.root, &inp).await;
    assert!(is_ask(&v), "{v:?}");
}

#[tokio::test]
async fn oracle_raises_never_lowers() {
    let h = Harness::new();
    let inp = input();
    // unknown program is ShellSafe (allow in auto); Destructive re-classifies as DeleteIn → ask
    h.policy.set_risk_oracle(Arc::new(Oracle(Some(Risk::Destructive))));
    let v = check(
        &h.policy,
        PermissionMode::Auto,
        &[shell("mystery")],
        "shell",
        &h.root,
        &inp,
    )
    .await;
    assert!(is_ask(&v), "oracle Destructive raises ShellSafe to delete: {v:?}");

    let h2 = Harness::new();
    h2.policy.set_risk_oracle(Arc::new(Oracle(None)));
    let v = check(&h2.policy, PermissionMode::Yolo, &[shell("mystery")], "shell", &h2.root, &inp).await;
    assert!(is_ask(&v), "oracle unsure asks: {v:?}");

    let h3 = Harness::new();
    h3.policy.set_risk_oracle(Arc::new(Oracle(Some(Risk::ReadOnly))));
    let v = check(
        &h3.policy,
        PermissionMode::Manual,
        &[shell("git branch -d x")],
        "shell",
        &h3.root,
        &inp,
    )
    .await;
    assert!(is_ask(&v), "oracle must not lower GitDestructive: {v:?}");
}
