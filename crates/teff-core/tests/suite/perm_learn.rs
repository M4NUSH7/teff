//! Learned approvals through the permission check (phase 13 unit 04, acceptance 2).

use crate::policy_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use policy_common::{Harness, check, file, input, is_ask, req, shell};
use teff_core::learned::{LearnedStore, entry_id};
use teff_core::permission::{Approval, Permissions, Verdict};
use teff_core::policy::{Risk, RiskOracle};
use teff_core::protocol::ApprovalDecision::{self, AllowAlways, AllowOnce, Deny};
use teff_core::protocol::PermissionMode::{self, Auto, Manual};
use teff_core::tool::{Action, ActionKind};
use teff_store::{Library, TeffHome};

const RULE: Verdict = Verdict::Allow { by: Approval::Rule };

struct Counting(AtomicUsize);

impl RiskOracle for Counting {
    fn shell_risk<'a>(&'a self, _command: &'a str) -> BoxFuture<'a, Option<Risk>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(Risk::ReadOnly) })
    }
}

fn project_id(h: &Harness) -> String {
    teff_store::project::discover(&h.root).unwrap().id
}

fn store(h: &Harness) -> Arc<LearnedStore> {
    let store = Arc::new(LearnedStore::open(&h.root, &TeffHome::at(h.home()), &project_id(h)));
    h.policy.set_learned(store.clone());
    store
}

fn observe(h: &Harness, mode: PermissionMode, tool: &str, action: &Action, decision: ApprovalDecision) {
    let inp = input();
    let actions = [action.clone()];
    h.policy.observe(&req(mode, &actions, None, tool, &h.root, &inp), decision);
}

async fn verdict(h: &Harness, mode: PermissionMode, tool: &str, action: &Action) -> Verdict {
    check(&h.policy, mode, std::slice::from_ref(action), tool, &h.root, &input()).await
}

fn delete(h: &Harness, name: &str) -> Action {
    file(ActionKind::Delete, h.root.join(name))
}

#[tokio::test]
async fn manual_allows_a_learned_exact_command_with_rule() {
    let h = Harness::new();
    store(&h);
    let test = shell("cargo test");
    assert!(is_ask(&verdict(&h, Manual, "shell", &test).await));
    observe(&h, Manual, "shell", &test, AllowAlways);
    assert_eq!(verdict(&h, Manual, "shell", &test).await, RULE);
    let other = shell("cargo test --release");
    assert!(is_ask(&verdict(&h, Manual, "shell", &other).await), "an exact signature does not widen");
}

#[tokio::test]
async fn auto_allows_a_learned_delete_with_rule() {
    let h = Harness::new();
    store(&h);
    let target = delete(&h, "build.log");
    assert!(is_ask(&verdict(&h, Auto, "write", &target).await));
    observe(&h, Auto, "write", &target, AllowAlways);
    assert_eq!(verdict(&h, Auto, "write", &target).await, RULE);
    assert_eq!(verdict(&h, Manual, "write", &target).await, RULE);
}

#[tokio::test]
async fn delete_in_learns_only_the_exact_path() {
    let h = Harness::new();
    store(&h);
    let (a, b) = (delete(&h, "a.txt"), delete(&h, "b.txt"));
    for _ in 0..3 {
        observe(&h, Auto, "write", &a, AllowOnce);
    }
    assert_eq!(verdict(&h, Auto, "write", &a).await, RULE);
    assert!(is_ask(&verdict(&h, Auto, "write", &b).await));
    for _ in 0..3 {
        observe(&h, Auto, "write", &delete(&h, "c.txt"), AllowOnce);
    }
    assert!(is_ask(&verdict(&h, Auto, "write", &b).await), "two approved deletes do not generalise");
}

#[tokio::test]
async fn classes_that_never_learn_never_hit() {
    let h = Harness::new();
    store(&h);
    let cases: Vec<(PermissionMode, &str, Action)> = vec![
        (Manual, "shell", shell("git push origin main")),
        (Auto, "shell", shell("git push -f origin main")),
        (Auto, "write", file(ActionKind::Delete, h.outside.join("sib.txt"))),
        (Auto, "other", Action::new(ActionKind::Other, "something else")),
    ];
    for (mode, tool, action) in cases {
        for _ in 0..3 {
            observe(&h, mode, tool, &action, AllowAlways);
        }
        let v = verdict(&h, mode, tool, &action).await;
        assert!(is_ask(&v), "{tool} {:?}: {v:?}", action.display);
    }
    assert!(h.policy.learned().unwrap().entries().is_empty());
}

#[tokio::test]
async fn three_allow_once_answers_promote_and_two_do_not() {
    let h = Harness::new();
    store(&h);
    let build = shell("cargo build");
    for _ in 0..2 {
        observe(&h, Manual, "shell", &build, AllowOnce);
    }
    assert!(is_ask(&verdict(&h, Manual, "shell", &build).await));
    observe(&h, Manual, "shell", &build, AllowOnce);
    assert_eq!(verdict(&h, Manual, "shell", &build).await, RULE);
}

#[tokio::test]
async fn deny_removes_a_learned_entry() {
    let h = Harness::new();
    let s = store(&h);
    let test = shell("cargo test");
    observe(&h, Manual, "shell", &test, AllowAlways);
    assert_eq!(verdict(&h, Manual, "shell", &test).await, RULE);
    observe(&h, Manual, "shell", &test, Deny);
    assert!(is_ask(&verdict(&h, Manual, "shell", &test).await));
    assert!(s.entries().is_empty());
}

#[tokio::test]
async fn an_unpinned_file_changes_nothing() {
    let h = Harness::new();
    let s = store(&h);
    let test = shell("cargo test");
    let text = format!(
        "version = 1\n\n[[approval]]\nid = \"{}\"\nsig = \"shell: cargo test\"\nclass = \"shell_safe\"\nstate = \"approved\"\ncount = 3\nlast = \"2026-10-29\"\n",
        entry_id("shell: cargo test")
    );
    let path = h.root.join(".teff").join("permissions.toml");
    std::fs::write(&path, &text).unwrap();
    assert!(is_ask(&verdict(&h, Manual, "shell", &test).await), "an unpinned file is not honoured");
    assert!(!h.policy.learn_unpinned());
    observe(&h, Manual, "shell", &shell("cargo build"), AllowAlways);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "an unpinned file is not rewritten");
    assert!(h.policy.learn_unpinned());
    assert!(!s.warnings().is_empty());
}

#[tokio::test]
async fn the_risk_oracle_is_skipped_on_a_learned_hit() {
    let h = Harness::new();
    let calls = Arc::new(Counting(AtomicUsize::new(0)));
    h.policy.set_risk_oracle(calls.clone());
    let tool = shell("fixture-unknown-tool");
    assert_eq!(verdict(&h, Auto, "shell", &tool).await.clone(), Verdict::Allow { by: Approval::Mode });
    assert_eq!(calls.0.load(Ordering::SeqCst), 1, "no store: the oracle is asked");
    store(&h);
    observe(&h, Auto, "shell", &tool, AllowAlways);
    assert_eq!(verdict(&h, Auto, "shell", &tool).await.clone(), Verdict::Allow { by: Approval::Mode });
    assert_eq!(calls.0.load(Ordering::SeqCst), 1, "a learned hit skips the oracle");
    let other = shell("fixture-unknown-other");
    verdict(&h, Auto, "shell", &other).await;
    assert_eq!(calls.0.load(Ordering::SeqCst), 2, "the same program without an entry is asked");
}

#[tokio::test]
async fn remember_writes_the_library_rule_only_without_a_store() {
    let h = Harness::new();
    let lib = || Library::open(&TeffHome::at(h.home())).unwrap().rules(&project_id(&h)).unwrap();
    let test = shell("cargo test");
    let inp = input();
    let actions = [test.clone()];
    let request = req(Manual, &actions, None, "shell", &h.root, &inp);
    h.policy.remember(&request);
    assert_eq!(lib(), ["shell(cargo test)"]);
    let with_store = Harness::new();
    store(&with_store);
    let lib = || Library::open(&TeffHome::at(with_store.home())).unwrap().rules(&project_id(&with_store)).unwrap();
    let request = req(Manual, &actions, None, "shell", &with_store.root, &inp);
    with_store.policy.remember(&request);
    assert!(lib().is_empty());
}
