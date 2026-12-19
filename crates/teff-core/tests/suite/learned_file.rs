//! Acceptance 4: file round trip, parse tolerance, size limits, folder creation.

use std::path::PathBuf;

use sha2::{Digest, Sha256};
use teff_core::learned::{Learnable, LearnError, LearnedStore, Signature, entry_id};
use teff_core::protocol::ApprovalDecision::AllowAlways;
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

fn sig(exact: &str) -> Signature {
    Signature { exact: exact.to_string(), general: None, class: Learnable::ShellSafe }
}

fn block(sig: &str, state: &str, count: u32) -> String {
    format!(
        "[[approval]]\nid = \"{}\"\nsig = \"{sig}\"\nclass = \"shell_safe\"\nstate = \"{state}\"\ncount = {count}\nlast = \"2026-10-01\"\n",
        entry_id(sig)
    )
}

#[test]
fn round_trip_keeps_comments_order_and_unknown_keys() {
    let e = env();
    let a = "shell: cargo build";
    let b = "shell: cargo check";
    let text = format!(
        "# my own header comment\nversion = 1\nextra = \"kept\"\n\n# about build\n[[approval]]\nid = \"{}\"\nsig = \"{a}\"\nclass = \"shell_safe\"\nstate = \"approved\"\ncount = 3   # approved thrice\nlast = \"2026-10-01\"\nnote = \"unknown entry key\"\n\n# about check\n{}",
        entry_id(a),
        block(b, "approved", 3)
    );
    e.write_pinned(&text);
    let s = e.store();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    s.observe(&sig(a), AllowAlways).unwrap();
    s.observe(&sig("shell: cargo test"), AllowAlways).unwrap();
    let out = std::fs::read_to_string(e.file()).unwrap();
    for keep in [
        "# my own header comment",
        "extra = \"kept\"",
        "# about build",
        "# about check",
        "note = \"unknown entry key\"",
        "count = 4   # approved thrice",
    ] {
        assert!(out.contains(keep), "missing {keep:?} in\n{out}");
    }
    let pos = |needle: &str| out.find(needle).unwrap_or_else(|| panic!("{needle} in\n{out}"));
    assert!(pos(a) < pos(b));
    assert!(pos(b) < pos("shell: cargo test\""));
    let sigs: Vec<String> = s.entries().into_iter().map(|x| x.sig).collect();
    assert_eq!(sigs, [a, b, "shell: cargo test"]);
}

#[test]
fn bad_entries_are_skipped_with_a_warning() {
    let e = env();
    let good = block("shell: cargo build", "approved", 3);
    let wrong_id = "[[approval]]\nid = \"deadbeef\"\nsig = \"shell: cargo check\"\nstate = \"approved\"\n";
    let bad_state = format!(
        "[[approval]]\nid = \"{}\"\nsig = \"shell: cargo doc\"\nstate = \"maybe\"\n",
        entry_id("shell: cargo doc")
    );
    let no_sig = "[[approval]]\nid = \"abcd1234\"\nstate = \"approved\"\n";
    e.write_pinned(&format!("version = 1\n\n{good}\n{wrong_id}\n{bad_state}\n{no_sig}"));
    let s = e.store();
    let entries = s.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].sig, "shell: cargo build");
    let warnings = s.warnings();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    for reason in ["id does not match sig", "unknown state", "missing sig"] {
        assert!(warnings.iter().any(|w| w.contains(reason) && w.contains("skipped")), "{reason}: {warnings:?}");
    }
    assert!(s.lookup(&sig("shell: cargo build")).is_some());
    assert!(s.lookup(&sig("shell: cargo check")).is_none());
    assert!(s.lookup(&sig("shell: cargo doc")).is_none());
}

#[test]
fn a_300_kib_file_is_not_honoured() {
    let e = env();
    let mut text = String::from("version = 1\n");
    while text.len() < 300 * 1024 {
        text.push_str("# padding padding padding padding padding padding padding\n");
    }
    text.push_str(&block("shell: cargo build", "approved", 3));
    e.write_pinned(&text);
    let s = e.store();
    assert_eq!(s.lookup(&sig("shell: cargo build")), None);
    assert!(s.entries().is_empty());
    let warnings = s.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("256 KiB"), "{warnings:?}");
    assert!(matches!(s.observe(&sig("shell: cargo check"), AllowAlways), Err(LearnError::Parse(_))));
}

fn many(n: usize) -> String {
    let mut text = String::from("version = 1\n");
    for i in 0..n {
        let s = format!("shell: s{i}");
        text.push_str(&format!("[[approval]]\nid = \"{}\"\nsig = \"{s}\"\nstate = \"approved\"\n", entry_id(&s)));
    }
    text
}

#[test]
fn two_thousand_entries_are_honoured_and_more_are_not() {
    let e = env();
    e.write_pinned(&many(2000));
    let s = e.store();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    assert_eq!(s.entries().len(), 2000);
    assert!(s.lookup(&sig("shell: s1999")).is_some());

    e.write_pinned(&many(2001));
    let s = e.store();
    assert_eq!(s.lookup(&sig("shell: s0")), None);
    assert!(s.entries().is_empty());
    assert!(s.warnings().iter().any(|w| w.contains("more than 2000")), "{:?}", s.warnings());
}

#[test]
fn a_syntax_error_is_not_honoured_and_not_overwritten() {
    let e = env();
    let text = "version = 1\n[[approval\nid = oops\n";
    e.write_pinned(text);
    let s = e.store();
    assert_eq!(s.warnings().len(), 1, "{:?}", s.warnings());
    assert!(matches!(s.observe(&sig("shell: cargo build"), AllowAlways), Err(LearnError::Parse(_))));
    assert_eq!(std::fs::read_to_string(e.file()).unwrap(), text);
}

#[test]
fn teff_folder_is_created_and_the_file_has_the_documented_shape() {
    let e = env();
    // Opening the project made `.teff/` for its store; the learned store must make it on its own too.
    std::fs::remove_dir_all(e.root.join(".teff")).unwrap();
    let s = e.store();
    let g = Signature {
        exact: "shell: cargo test -p a".to_string(),
        general: Some("cargo test -p paths=none".to_string()),
        class: Learnable::ShellSafe,
    };
    s.observe(&g, AllowAlways).unwrap();
    assert!(e.file().is_file());
    let leftovers: Vec<_> = std::fs::read_dir(e.root.join(".teff"))
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.starts_with("# teff learned approvals."), "{text}");
    let doc: toml::Table = text.parse().unwrap();
    assert_eq!(doc["version"].as_integer(), Some(1));
    let entry = &doc["approval"].as_array().unwrap()[0];
    assert_eq!(entry["id"].as_str(), Some(entry_id(&g.exact).as_str()));
    assert_eq!(entry["sig"].as_str(), Some("shell: cargo test -p a"));
    assert_eq!(entry["general"].as_str(), Some("cargo test -p paths=none"));
    assert_eq!(entry["class"].as_str(), Some("shell_safe"));
    assert_eq!(entry["state"].as_str(), Some("approved"));
    assert_eq!(entry["count"].as_integer(), Some(1));
    assert_eq!(entry["last"].as_str(), Some(chrono::Utc::now().format("%Y-%m-%d").to_string().as_str()));
}

#[test]
fn another_writers_temp_file_is_left_alone() {
    let e = env();
    std::fs::create_dir_all(e.root.join(".teff")).unwrap();
    let other = e.root.join(".teff").join("permissions.toml.tmp");
    std::fs::write(&other, "other writer").unwrap();
    e.store().observe(&sig("shell: cargo build"), AllowAlways).unwrap();
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.contains(&entry_id("shell: cargo build")), "{text}");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "other writer");
}
