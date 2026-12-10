//! Acceptance 5: the project file is honoured only while its hash equals the library pin.

use std::io::Write;
use std::path::PathBuf;

use teff_core::learned::{Learnable, LearnError, LearnedStore, Level, Signature, entry_id};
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

    fn file(&self) -> PathBuf {
        self.root.join(".teff").join("permissions.toml")
    }

    fn append(&self, text: &str) {
        let mut f = std::fs::OpenOptions::new().append(true).open(self.file()).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }
}

fn sig(exact: &str) -> Signature {
    Signature { exact: exact.to_string(), general: None, class: Learnable::ShellSafe }
}

fn block(sig: &str) -> String {
    format!(
        "\n[[approval]]\nid = \"{}\"\nsig = \"{sig}\"\nclass = \"shell_safe\"\nstate = \"approved\"\ncount = 3\nlast = \"2026-10-29\"\n",
        entry_id(sig)
    )
}

#[test]
fn a_file_teff_wrote_is_honoured_after_reopen() {
    let e = env();
    e.store().observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    let again = e.store();
    assert!(again.warnings().is_empty(), "{:?}", again.warnings());
    assert_eq!(again.lookup(&sig("shell: cargo build")).unwrap().level, Level::Exact);
}

#[test]
fn a_hand_appended_entry_is_ignored_until_accepted() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    assert!(s.lookup(&sig("shell: cargo build")).is_some());
    e.append(&block("shell: cargo check"));

    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    assert_eq!(s.lookup(&sig("shell: cargo check")), None);
    let before = std::fs::read_to_string(e.file()).unwrap();
    assert_eq!(s.observe(&sig("shell: cargo test"), AllowAlways), Err(LearnError::Unpinned));
    assert_eq!(s.observe(&sig("shell: cargo build"), AllowOnce), Err(LearnError::Unpinned));
    assert_eq!(s.remove(&entry_id("shell: cargo build")), Err(LearnError::Unpinned));
    assert_eq!(s.copy_to_global(&entry_id("shell: cargo check")), Err(LearnError::Unpinned));
    assert_eq!(std::fs::read_to_string(e.file()).unwrap(), before, "nothing was written");
    let warnings = s.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("changed outside teff") && warnings[0].contains("/permissions accept"));
    assert_eq!(s.entries().len(), 2, "unhonoured entries are still listed");

    assert_eq!(s.accept_changed(), Ok(2));
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    assert!(s.lookup(&sig("shell: cargo build")).is_some());
    assert!(s.lookup(&sig("shell: cargo check")).is_some());
    s.observe(&sig("shell: cargo test"), AllowAlways).unwrap();
    assert!(s.lookup(&sig("shell: cargo test")).is_some());
}

#[test]
fn widening_a_seen_entry_by_hand_does_not_apply() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo build"), AllowOnce).unwrap();
    let text = std::fs::read_to_string(e.file()).unwrap();
    std::fs::write(e.file(), text.replace("state = \"seen\"", "state = \"approved\"")).unwrap();
    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    assert_eq!(e.store().lookup(&sig("shell: cargo build")), None);
}

#[test]
fn a_copied_file_without_a_pin_is_not_honoured() {
    let e = env();
    std::fs::create_dir_all(e.root.join(".teff")).unwrap();
    std::fs::write(e.file(), format!("version = 1\n{}", block("shell: cargo build"))).unwrap();
    let s = e.store();
    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    let warnings = s.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("not pinned"), "{warnings:?}");
    assert_eq!(s.observe(&sig("shell: cargo check"), AllowAlways), Err(LearnError::Unpinned));
    assert_eq!(s.accept_changed(), Ok(1));
    assert!(s.lookup(&sig("shell: cargo build")).is_some());
    assert!(e.store().warnings().is_empty());
}

#[test]
fn deleting_the_file_leaves_an_empty_honoured_store() {
    let e = env();
    let s = e.store();
    s.observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    std::fs::remove_file(e.file()).unwrap();
    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    assert!(s.entries().is_empty());
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    s.observe(&sig("shell: cargo check"), AllowAlways).unwrap();
    assert!(s.lookup(&sig("shell: cargo check")).is_some());
    assert!(e.store().lookup(&sig("shell: cargo check")).is_some());
}

#[test]
fn a_failed_pin_write_keeps_the_file_and_it_is_not_honoured() {
    let e = env();
    let s = LearnedStore::open(&e.root, &e.home, "ffffffff");
    let r = s.observe(&sig("shell: cargo build"), AllowAlways);
    assert!(matches!(r, Err(LearnError::Library(_))), "{r:?}");
    assert!(e.file().is_file());
    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    assert_eq!(s.warnings().len(), 1, "{:?}", s.warnings());
}

#[test]
fn a_pin_from_another_project_does_not_apply() {
    let e = env();
    e.store().observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    let other_root = e.root.parent().unwrap().join("other");
    std::fs::create_dir_all(other_root.join(".git")).unwrap();
    std::fs::create_dir_all(other_root.join(".teff")).unwrap();
    std::fs::copy(e.file(), other_root.join(".teff").join("permissions.toml")).unwrap();
    let other = project::discover(&other_root).unwrap();
    Library::open(&e.home).unwrap().touch(&other).unwrap();
    let s = LearnedStore::open(&other.root, &e.home, &other.id);
    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    assert_eq!(s.warnings().len(), 1);
}
