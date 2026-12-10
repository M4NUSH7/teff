//! Acceptance 2: exact equality, counted general matches, no pattern relation.

use std::path::PathBuf;

use teff_core::learned::{
    Learnable, LearnedStore, Level, Scope, Signature, entry_id,
};
use teff_core::protocol::ApprovalDecision::{AllowAlways, AllowOnce};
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

    fn write_global(&self, entries: &[(&str, Option<&str>, &str)]) {
        let mut text = String::from("version = 1\n");
        for (sig, general, class) in entries {
            text.push_str(&format!("\n[[approval]]\nid = \"{}\"\nsig = \"{sig}\"\n", entry_id(sig)));
            if let Some(g) = general {
                text.push_str(&format!("general = \"{g}\"\n"));
            }
            text.push_str(&format!("class = \"{class}\"\nstate = \"approved\"\ncount = 3\nlast = \"2026-10-29\"\n"));
        }
        std::fs::write(self.home.root().join("permissions.toml"), text).unwrap();
    }
}

fn sig(exact: &str, general: Option<&str>, class: Learnable) -> Signature {
    Signature { exact: exact.to_string(), general: general.map(str::to_string), class }
}

const GEN: &str = "cargo test --all-features,--workspace,-p paths=none";

#[test]
fn exact_hit_only_on_equal_text() {
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo test --workspace", None, Learnable::ShellSafe);
    s.observe(&a, AllowAlways).unwrap();
    let hit = s.lookup(&a).unwrap();
    assert_eq!(hit.level, Level::Exact);
    assert_eq!(hit.scope, Scope::Project);
    assert_eq!(hit.id, entry_id(&a.exact));
    for other in [
        "shell: cargo test --workspace ",
        "shell: Cargo test --workspace",
        "shell: cargo test",
        "shell: cargo test --workspace --all-features",
        "shell: cargo",
        "write: cargo test --workspace",
    ] {
        assert_eq!(s.lookup(&sig(other, None, Learnable::ShellSafe)), None, "{other}");
    }
}

#[test]
fn star_entry_matches_nothing_but_itself() {
    let e = env();
    let s = e.store();
    for text in ["shell: cargo *", "write: src/*", "read: /tmp/?", "delete: *"] {
        s.observe(&sig(text, None, Learnable::ShellSafe), AllowAlways).unwrap();
    }
    assert!(s.lookup(&sig("shell: cargo *", None, Learnable::ShellSafe)).is_some());
    for other in ["shell: cargo test", "shell: cargo ", "write: src/a.rs", "read: /tmp/a", "delete: a"] {
        assert_eq!(s.lookup(&sig(other, None, Learnable::ShellSafe)), None, "{other}");
    }
}

#[test]
fn two_approved_entries_make_a_general_hit() {
    let e = env();
    let s = e.store();
    let one = sig("shell: cargo test -p a --workspace --all-features", Some(GEN), Learnable::ShellSafe);
    let two = sig("shell: cargo test --all-features --workspace -p b", Some(GEN), Learnable::ShellSafe);
    let third = sig("shell: cargo test --workspace --all-features -p c", Some(GEN), Learnable::ShellSafe);
    s.observe(&one, AllowAlways).unwrap();
    assert_eq!(s.lookup(&third), None, "one entry is not enough");
    s.observe(&two, AllowAlways).unwrap();
    let hit = s.lookup(&third).unwrap();
    assert_eq!(hit.level, Level::General);
    assert_eq!(hit.scope, Scope::Project);
    assert!([entry_id(&one.exact), entry_id(&two.exact)].contains(&hit.id));
    let other_general = sig("shell: cargo test -p c", Some("cargo test -p paths=none"), Learnable::ShellSafe);
    assert_eq!(s.lookup(&other_general), None);
    let no_general = sig("shell: cargo test -p d --workspace --all-features", None, Learnable::ShellSafe);
    assert_eq!(s.lookup(&no_general), None);
}

#[test]
fn exact_wins_over_general() {
    let e = env();
    let s = e.store();
    let one = sig("shell: cargo test -p a --workspace --all-features", Some(GEN), Learnable::ShellSafe);
    let two = sig("shell: cargo test --all-features --workspace -p b", Some(GEN), Learnable::ShellSafe);
    s.observe(&one, AllowAlways).unwrap();
    s.observe(&two, AllowAlways).unwrap();
    assert_eq!(s.lookup(&one).unwrap().level, Level::Exact);
}

#[test]
fn seen_entries_never_hit_or_support() {
    let e = env();
    let s = e.store();
    let one = sig("shell: cargo test -p a --workspace --all-features", Some(GEN), Learnable::ShellSafe);
    let two = sig("shell: cargo test --all-features --workspace -p b", Some(GEN), Learnable::ShellSafe);
    let third = sig("shell: cargo test --workspace --all-features -p c", Some(GEN), Learnable::ShellSafe);
    s.observe(&one, AllowOnce).unwrap();
    s.observe(&two, AllowOnce).unwrap();
    assert_eq!(s.lookup(&one), None);
    assert_eq!(s.lookup(&two), None);
    assert_eq!(s.lookup(&third), None);
    s.observe(&one, AllowAlways).unwrap();
    assert_eq!(s.lookup(&third), None, "one approved plus one seen is not enough");
}

#[test]
fn delete_entries_never_produce_a_general_hit() {
    let e = env();
    e.write_global(&[
        ("shell: rm ./a", Some("rm paths=in"), "delete_in"),
        ("shell: rm ./b", Some("rm paths=in"), "delete_in"),
        ("read: /x/a", Some("rm paths=in"), "read_out"),
    ]);
    let s = e.store();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    let exact = sig("shell: rm ./a", None, Learnable::DeleteIn);
    assert_eq!(s.lookup(&exact).unwrap().scope, Scope::Global);
    let spoof_delete = sig("shell: rm ./c", Some("rm paths=in"), Learnable::DeleteIn);
    assert_eq!(s.lookup(&spoof_delete), None);
    let spoof_safe = sig("shell: rm ./c", Some("rm paths=in"), Learnable::ShellSafe);
    assert_eq!(s.lookup(&spoof_safe), None);
}

#[test]
fn project_wins_and_general_support_spans_scopes() {
    let e = env();
    let one = sig("shell: cargo test -p a --workspace --all-features", Some(GEN), Learnable::ShellSafe);
    let two = sig("shell: cargo test --all-features --workspace -p b", Some(GEN), Learnable::ShellSafe);
    let third = sig("shell: cargo test --workspace --all-features -p c", Some(GEN), Learnable::ShellSafe);
    e.write_global(&[
        (one.exact.as_str(), Some(GEN), "shell_safe"),
        ("shell: cargo build", None, "shell_safe"),
    ]);
    let s = e.store();
    assert_eq!(s.lookup(&one).unwrap().scope, Scope::Global);
    assert_eq!(s.lookup(&third), None);
    s.observe(&two, AllowAlways).unwrap();
    assert_eq!(s.lookup(&third).unwrap().level, Level::General);
    s.observe(&sig("shell: cargo build", None, Learnable::ShellSafe), AllowAlways).unwrap();
    assert_eq!(
        s.lookup(&sig("shell: cargo build", None, Learnable::ShellSafe)).unwrap().scope,
        Scope::Project
    );
}

#[test]
fn the_same_signature_in_both_scopes_counts_once() {
    let e = env();
    let one = sig("shell: cargo test -p a --workspace --all-features", Some(GEN), Learnable::ShellSafe);
    let third = sig("shell: cargo test --workspace --all-features -p c", Some(GEN), Learnable::ShellSafe);
    e.write_global(&[(one.exact.as_str(), Some(GEN), "shell_safe")]);
    let s = e.store();
    s.observe(&one, AllowAlways).unwrap();
    assert_eq!(s.lookup(&third), None);
}
