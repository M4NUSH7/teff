//! Library mode/rules, yolo confirm, remember.

use crate::policy_common;

use policy_common::{Harness, check, input, is_allow, req, shell};
use teff_core::permission::{Approval, Permissions, Verdict};
use teff_core::protocol::PermissionMode;
use teff_store::{Library, TeffHome, project};

#[test]
fn mode_and_rules_survive_reopen() {
    let h = Harness::new();
    let home = TeffHome::at(h.home());
    let lib = Library::open(&home).unwrap();
    let proj = project::discover(&h.root).unwrap();
    lib.set_mode(&proj.id, "auto", false).unwrap();
    lib.add_rule(&proj.id, "shell(cargo test)").unwrap();
    let again = Library::open(&home).unwrap();
    let (mode, confirmed) = again.mode(&proj.id).unwrap().unwrap();
    assert_eq!(mode, "auto");
    assert_eq!(confirmed, None);
    assert_eq!(again.rules(&proj.id).unwrap(), ["shell(cargo test)"]);
}

#[test]
fn yolo_confirm_then_set_then_second_needs_confirm_is_none() {
    let h = Harness::new();
    assert!(h.policy.needs_confirm(PermissionMode::Manual).is_none());
    let first = h.policy.needs_confirm(PermissionMode::Yolo).unwrap();
    assert!(first.contains("enter yolo?"), "{first}");
    assert!(h.policy.set_mode(PermissionMode::Yolo).is_err());
    h.policy.confirm_mode(PermissionMode::Yolo);
    h.policy.set_mode(PermissionMode::Yolo).unwrap();
    assert!(h.policy.needs_confirm(PermissionMode::Yolo).is_none());
}

#[tokio::test]
async fn remember_writes_exact_rule() {
    let h = Harness::new();
    let inp = input();
    let actions = [shell("cargo test --workspace")];
    let r = req(PermissionMode::Manual, &actions, None, "shell", &h.root, &inp);
    h.policy.remember(&r);
    let home = TeffHome::at(h.home());
    let lib = Library::open(&home).unwrap();
    let proj = project::discover(&h.root).unwrap();
    let rules = lib.rules(&proj.id).unwrap();
    assert!(
        rules.iter().any(|x| x == "shell(cargo test --workspace)"),
        "{rules:?}"
    );
    let v = check(
        &h.policy,
        PermissionMode::Manual,
        &actions,
        "shell",
        &h.root,
        &inp,
    )
    .await;
    match v {
        Verdict::Allow { by } => assert_eq!(by, Approval::Rule),
        other => panic!("{other:?}"),
    }
    let _ = is_allow(&v);
}

#[test]
fn install_registers_policy() {
    let h = Harness::new();
    assert_eq!(h.policy.initial_mode(), PermissionMode::Manual);
}
