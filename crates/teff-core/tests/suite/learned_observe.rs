//! Acceptance 3: promotion, allow always, deny, dates, support removal.

use std::path::PathBuf;

use sha2::{Digest, Sha256};
use teff_core::learned::{
    EntryState, Learnable, LearnedStore, Level, PROMOTE_AFTER, Signature, entry_id,
};
use teff_core::protocol::ApprovalDecision::{AllowAlways, AllowOnce, Deny};
use teff_store::{Library, TeffHome, project};

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: TeffHome,
    id: String,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = project::canonical(tmp.path()).unwrap();
    let root = base.join("proj");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let home = TeffHome::at(base.join("home"));
    let proj = project::discover(&root).unwrap();
    Library::open(&home).unwrap().touch(&proj).unwrap();
    Env { _tmp: tmp, root: proj.root.clone(), home, id: proj.id }
}

impl Env {
    fn store(&self) -> LearnedStore {
        LearnedStore::open(&self.root, &self.home, &self.id)
    }

    fn file(&self) -> PathBuf {
        self.root.join(".teff").join("permissions.toml")
    }

    fn write_pinned(&self, text: &str) {
        std::fs::create_dir_all(self.root.join(".teff")).unwrap();
        std::fs::write(self.file(), text).unwrap();
        let sha: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        Library::open(&self.home).unwrap().pin(&self.id, "permissions.toml", &sha).unwrap();
    }
}

fn sig(exact: &str, general: Option<&str>) -> Signature {
    Signature { exact: exact.to_string(), general: general.map(str::to_string), class: Learnable::ShellSafe }
}

const GEN: &str = "cargo test --all-features,--workspace,-p paths=none";

#[test]
fn three_allow_once_calls_promote() {
    assert_eq!(PROMOTE_AFTER, 3);
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo test --workspace", None);
    for n in 1..=2u32 {
        s.observe(&a, AllowOnce).unwrap();
        let entries = s.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].state, EntryState::Seen);
        assert_eq!(entries[0].count, n);
        assert_eq!(s.lookup(&a), None, "after {n}");
    }
    s.observe(&a, AllowOnce).unwrap();
    let entries = s.entries();
    assert_eq!(entries[0].state, EntryState::Approved);
    assert_eq!(entries[0].count, 3);
    assert_eq!(s.lookup(&a).unwrap().level, Level::Exact);
}

#[test]
fn allow_always_approves_at_once() {
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo build", None);
    s.observe(&a, AllowAlways).unwrap();
    let entries = s.entries();
    assert_eq!(entries[0].state, EntryState::Approved);
    assert_eq!(entries[0].count, 1);
    assert!(s.lookup(&a).is_some());
}

#[test]
fn allow_once_never_demotes_an_approved_entry() {
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo build", None);
    s.observe(&a, AllowAlways).unwrap();
    s.observe(&a, AllowOnce).unwrap();
    let entries = s.entries();
    assert_eq!(entries[0].state, EntryState::Approved);
    assert_eq!(entries[0].count, 2);
    assert!(s.lookup(&a).is_some());
}

#[test]
fn deny_removes_the_entry_approved_or_seen() {
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo build", None);
    let b = sig("shell: cargo check", None);
    s.observe(&a, AllowAlways).unwrap();
    s.observe(&b, AllowOnce).unwrap();
    s.observe(&a, Deny).unwrap();
    s.observe(&b, Deny).unwrap();
    assert_eq!(s.lookup(&a), None);
    assert!(s.entries().is_empty());
    s.observe(&b, AllowOnce).unwrap();
    assert_eq!(s.entries()[0].count, 1, "a denied entry restarts its count");
}

#[test]
fn deny_without_an_entry_writes_nothing() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo build", None), Deny).unwrap();
    assert!(!e.file().exists());
}

#[test]
fn last_is_todays_utc_date() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo build", None), AllowAlways).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    assert_eq!(s.entries()[0].last, today);
}

#[test]
fn deny_of_a_support_entry_drops_the_general_hit() {
    let e = env();
    let s = e.store();
    let one = sig("shell: cargo test -p a --workspace --all-features", Some(GEN));
    let two = sig("shell: cargo test --all-features --workspace -p b", Some(GEN));
    let third = sig("shell: cargo test --workspace --all-features -p c", Some(GEN));
    s.observe(&one, AllowAlways).unwrap();
    s.observe(&two, AllowAlways).unwrap();
    assert_eq!(s.lookup(&third).unwrap().level, Level::General);
    s.observe(&one, Deny).unwrap();
    assert_eq!(s.lookup(&third), None);
}

#[test]
fn general_and_class_are_stored_with_the_entry() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo test -p a", Some(GEN)), AllowAlways).unwrap();
    let entry = &s.entries()[0];
    assert_eq!(entry.general.as_deref(), Some(GEN));
    assert_eq!(entry.class, "shell_safe");
    assert_eq!(entry.id, entry_id("shell: cargo test -p a"));
}

#[test]
fn old_seen_entries_are_dropped_at_the_next_save() {
    let e = env();
    let old_seen = "shell: old seen";
    let old_approved = "shell: old approved";
    let text = format!(
        "version = 1\n\n[[approval]]\nid = \"{}\"\nsig = \"{old_seen}\"\nclass = \"shell_safe\"\nstate = \"seen\"\ncount = 1\nlast = \"2026-01-01\"\n\n[[approval]]\nid = \"{}\"\nsig = \"{old_approved}\"\nclass = \"shell_safe\"\nstate = \"approved\"\ncount = 3\nlast = \"2026-01-01\"\n",
        entry_id(old_seen),
        entry_id(old_approved)
    );
    e.write_pinned(&text);
    let s = e.store();
    assert_eq!(s.entries().len(), 2);
    s.observe(&sig("shell: cargo build", None), AllowAlways).unwrap();
    let sigs: Vec<String> = s.entries().into_iter().map(|x| x.sig).collect();
    assert_eq!(sigs, [old_approved, "shell: cargo build"]);
}
