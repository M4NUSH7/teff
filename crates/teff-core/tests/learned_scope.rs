//! Acceptance 6 and 7: global scope, copy and remove by id, a malformed global file, isolation.

use std::path::PathBuf;

use teff_core::learned::{EntryState, Learnable, LearnedStore, Level, Scope, Signature, entry_id};
use teff_core::protocol::ApprovalDecision::{AllowAlways, AllowOnce};
use teff_store::{Library, TeffHome, project};

struct Env {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    home: TeffHome,
    first: project::ProjectRef,
}

fn make_project(base: &std::path::Path, home: &TeffHome, name: &str) -> project::ProjectRef {
    let root = base.join(name);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let proj = project::discover(&root).unwrap();
    Library::open(home).unwrap().touch(&proj).unwrap();
    proj
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = project::canonical(tmp.path()).unwrap();
    let home = TeffHome::at(base.join("home"));
    let first = make_project(&base, &home, "one");
    Env { _tmp: tmp, base, home, first }
}

impl Env {
    fn store(&self) -> LearnedStore {
        LearnedStore::open(&self.first.root, &self.home, &self.first.id)
    }

    fn second(&self) -> LearnedStore {
        let p = make_project(&self.base, &self.home, "two");
        LearnedStore::open(&p.root, &self.home, &p.id)
    }

    fn global_file(&self) -> PathBuf {
        self.home.root().join("permissions.toml")
    }
}

fn sig(exact: &str) -> Signature {
    Signature { exact: exact.to_string(), general: None, class: Learnable::ShellSafe }
}

#[test]
fn copy_to_global_is_matched_by_a_second_project() {
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo build");
    let b = sig("shell: cargo check");
    s.observe(&a, AllowAlways).unwrap();
    s.observe(&b, AllowOnce).unwrap();
    let second = e.second();
    assert_eq!(second.lookup(&a), None);

    assert_eq!(s.copy_to_global(&entry_id(&a.exact)), Ok(true));
    assert_eq!(s.copy_to_global(&entry_id(&b.exact)), Ok(true), "a seen entry copies as approved");
    assert!(e.global_file().is_file());
    let hit = second.lookup(&a).unwrap();
    assert_eq!((hit.level, hit.scope), (Level::Exact, Scope::Global));
    assert!(second.lookup(&b).is_some());
    let copied: Vec<_> = second.entries().into_iter().filter(|x| x.scope == Scope::Global).collect();
    assert_eq!(copied.len(), 2);
    assert!(copied.iter().all(|x| x.state == EntryState::Approved));
    assert_eq!(copied.iter().find(|x| x.sig == b.exact).unwrap().count, 1);
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
}

#[test]
fn copy_needs_a_project_entry() {
    let e = env();
    let s = e.store();
    assert_eq!(s.copy_to_global("00000000"), Ok(false));
    s.observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    s.copy_to_global(&entry_id("shell: cargo build")).unwrap();
    s.remove(&entry_id("shell: cargo build")).unwrap();
    assert_eq!(s.copy_to_global(&entry_id("shell: cargo build")), Ok(false), "a global-only entry");
}

#[test]
fn copy_keeps_the_comments_of_the_global_file() {
    let e = env();
    std::fs::write(e.global_file(), "# my global notes\nversion = 1\n").unwrap();
    let s = e.store();
    s.observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    s.copy_to_global(&entry_id("shell: cargo build")).unwrap();
    let text = std::fs::read_to_string(e.global_file()).unwrap();
    assert!(text.contains("# my global notes"), "{text}");
    assert!(text.contains("shell: cargo build"), "{text}");
}

#[test]
fn remove_by_id_works_in_both_scopes() {
    let e = env();
    let s = e.store();
    let a = sig("shell: cargo build");
    let id = entry_id(&a.exact);
    s.observe(&a, AllowAlways).unwrap();
    s.copy_to_global(&id).unwrap();
    assert_eq!(s.entries().len(), 2);

    assert_eq!(s.remove(&id), Ok(true), "project first");
    let left = s.entries();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].scope, Scope::Global);
    assert_eq!(s.lookup(&a).unwrap().scope, Scope::Global);

    assert_eq!(s.remove(&id), Ok(true), "then global");
    assert!(s.entries().is_empty());
    assert_eq!(s.lookup(&a), None);
    assert_eq!(s.remove(&id), Ok(false));
    assert_eq!(s.remove("00000000"), Ok(false));
}

#[test]
fn a_malformed_global_file_is_ignored_and_the_project_still_works() {
    let e = env();
    std::fs::write(e.global_file(), "version = 1\n[[approval\nnot toml at all\n").unwrap();
    let s = e.store();
    let a = sig("shell: cargo build");
    s.observe(&a, AllowAlways).unwrap();
    assert_eq!(s.lookup(&a).unwrap().scope, Scope::Project);
    let warnings = s.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("global permissions.toml"), "{warnings:?}");
    assert_eq!(s.entries().len(), 1);
    assert!(s.copy_to_global(&entry_id(&a.exact)).is_err());
}

#[test]
fn global_file_lives_under_the_teff_home_and_nothing_else_is_touched() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    s.copy_to_global(&entry_id("shell: cargo build")).unwrap();
    assert!(e.home.root().join("permissions.toml").is_file());
    assert!(e.first.root.join(".teff").join("permissions.toml").is_file());
    let tmp_files: Vec<_> = [e.home.root().to_path_buf(), e.first.root.join(".teff")]
        .iter()
        .flat_map(|d| std::fs::read_dir(d).unwrap().map(|x| x.unwrap().file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(tmp_files.is_empty(), "{tmp_files:?}");
}
