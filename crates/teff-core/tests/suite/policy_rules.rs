//! Rule matching: wildcards, per-segment deny/allow, unparseable rule is a warning.

use crate::policy_common;

use policy_common::{Harness, check, file, input, is_ask, is_deny, shell};
use teff_core::permission::{Approval, Verdict};
use teff_core::protocol::PermissionMode;
use teff_core::tool::ActionKind;

#[tokio::test]
async fn wildcard_matching() {
    let mut h = Harness::new();
    h.policy.set_lists(&["shell(rm *)"], &[], &["read(*)"]);
    let inp = input();
    let v = check(&h.policy, PermissionMode::Yolo, &[shell("rm inside.txt")], "shell", &h.root, &inp).await;
    assert!(is_deny(&v), "{v:?}");
    let v = check(
        &h.policy,
        PermissionMode::Manual,
        &[file(ActionKind::Read, h.inside())],
        "read",
        &h.root,
        &inp,
    )
    .await;
    match v {
        Verdict::Allow { .. } => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn compound_deny_any_segment_allow_every_segment() {
    let mut h = Harness::new();
    h.policy.set_lists(&["shell(rm *)"], &[], &[]);
    let inp = input();
    let v = check(
        &h.policy,
        PermissionMode::Yolo,
        &[shell("echo hi && rm inside.txt")],
        "shell",
        &h.root,
        &inp,
    )
    .await;
    assert!(is_deny(&v), "deny if any segment matches: {v:?}");

    let mut h = Harness::new();
    h.policy.set_lists(&[], &[], &["shell(echo *)"]);
    let v = check(&h.policy, PermissionMode::Manual, &[shell("echo a && echo b")], "shell", &h.root, &inp).await;
    match v {
        Verdict::Allow { by } => assert_eq!(by, Approval::Rule),
        other => panic!("allow only if every segment matches: {other:?}"),
    }
    let v = check(&h.policy, PermissionMode::Manual, &[shell("echo a && ls")], "shell", &h.root, &inp).await;
    assert!(is_ask(&v), "allow fails if one segment misses: {v:?}");
}

#[test]
fn bad_rule_is_a_warning() {
    let mut h = Harness::new();
    h.policy.set_lists(&["not-a-rule", "shell(x)"], &[], &[]);
    assert!(
        h.policy.warnings().iter().any(|w| w.contains("not-a-rule")),
        "{:?}",
        h.policy.warnings()
    );
}
