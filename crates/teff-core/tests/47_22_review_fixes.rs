//! Review fixes of the first memory wave (47-22).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::PathBuf;
use std::sync::Arc;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::ids::{mem_display, resolve};
use teff_core::memory::recall::sources::history::{self, HistoryRoots};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::verify::{CiteState, Verifier};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_core::sot::{Keyword, Vocabulary};

const SOT: &str = "[[keyword]]\nname = \"SECURITY\"\ndescription = \"Sign-in code\"\naliases = [\"auth\"]\n\n\
                   [[keyword]]\nname = \"GO\"\ndescription = \"Go code\"\n";
const CLASH: &str = "`AUTH` is a keyword name or another keyword's alias";

fn names(v: &Vocabulary) -> Vec<&str> {
    v.all().iter().map(|k| k.name.as_str()).collect()
}

fn rooted() -> (tempfile::TempDir, Arc<teff_store::Db>, PathBuf, MemoryStore) {
    let (tmp, db) = open_db();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let store = MemoryStore::new(db.clone()).with_root(repo.clone());
    (tmp, db, repo, store)
}

fn git(root: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git").args(args).current_dir(root).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn add_refuses_an_alias_as_a_name() {
    let mut v = Vocabulary::parse(SOT).unwrap();
    let k = Keyword { name: "AUTH".into(), description: "Sign-in".into(), active: true, paths: Vec::new() };
    let err = v.add(k).expect_err("an alias is not a free name");
    assert!(err.to_string().contains(CLASH), "{err}");
    assert_eq!(names(&v), ["SECURITY", "GO"]);
    let tmp = tempfile::tempdir().unwrap();
    v.save(tmp.path()).unwrap();
    assert_eq!(names(&Vocabulary::load(tmp.path()).unwrap()), ["SECURITY", "GO"]);
}

#[test]
fn rename_refuses_an_alias_as_a_name() {
    let mut v = Vocabulary::parse(SOT).unwrap();
    let err = v.rename("GO", "AUTH").expect_err("an alias of another keyword is not a free name");
    assert!(err.to_string().contains(CLASH), "{err}");
    assert_eq!(names(&v), ["SECURITY", "GO"]);
    let tmp = tempfile::tempdir().unwrap();
    v.save(tmp.path()).unwrap();
    assert_eq!(names(&Vocabulary::load(tmp.path()).unwrap()), ["SECURITY", "GO"]);
}

#[test]
fn a_cited_directory_is_current() {
    let (_tmp, db, repo, store) = rooted();
    std::fs::create_dir_all(repo.join("src/memory")).unwrap();
    std::fs::write(repo.join("src/memory/mod.rs"), "fn one() {}\n").unwrap();
    git(&repo, &["init", "--quiet"]);
    for (key, value) in [("user.name", "t"), ("user.email", "t@example.invalid"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
        git(&repo, &["config", key, value]);
    }
    git(&repo, &["add", "--", "src"]);
    git(&repo, &["commit", "--quiet", "-m", "add a folder"]);
    let mut n = NewMemory::new("the memory code lives in one folder", MemoryType::Convention);
    n.sources = vec!["src/memory".into()];
    let m = store.insert(&n).unwrap();
    let verifier = Verifier::new(db, repo);
    assert_eq!(verifier.cite_state_of(&m), CiteState::Current);
    assert_ne!(verifier.check_id(&format!("mem:{}", m.id)).unwrap(), VerifyState::Stale);
}

#[test]
fn a_deleted_memory_does_not_resolve() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db.clone());
    let m = store.insert(&NewMemory::new("use sqlite for the store", MemoryType::Decision)).unwrap();
    let forms = [
        format!("mem:{}", m.id),
        mem_display(&m.id, m.created_at),
        format!("mem:{}", &m.id[m.id.len() - 8..]),
    ];
    db.flush().unwrap();
    for form in &forms {
        assert_eq!(resolve(&db, form).unwrap(), Some(format!("mem:{}", m.id)), "{form}");
    }
    store.delete(&m.id, false).unwrap();
    for form in &forms {
        assert_eq!(resolve(&db, form).unwrap(), None, "{form}");
    }
}

#[test]
fn md_underscore_is_not_a_wildcard() {
    let (_tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let id = "md:docs/myXfile.md#intro";
    index
        .upsert(&RecallRow {
            id: id.into(),
            kind: RecallKind::Summary,
            at: 1,
            line: "intro".into(),
            body: String::new(),
            keys: Keys::default(),
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: id.into(),
            valid_from: Some(1),
            valid_to: None,
        })
        .unwrap();
    db.flush().unwrap();
    assert_eq!(resolve(&db, "md:docs/my_file.md").unwrap(), None);
    assert_eq!(resolve(&db, "md:docs/my%.md").unwrap(), None);
    assert_eq!(resolve(&db, "md:docs/myXfile.md").unwrap(), Some(id.into()));
}

#[test]
fn a_dated_note_is_not_an_adr() {
    let (tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let root = tmp.path().join("project");
    std::fs::create_dir_all(root.join("decisions")).unwrap();
    std::fs::write(root.join("decisions/0019-search.md"), "# Search\n").unwrap();
    std::fs::write(root.join("decisions/2024-05-01-notes.md"), "# Notes\n").unwrap();
    std::fs::write(root.join("decisions/20240501-notes.md"), "# More notes\n").unwrap();
    let roots = HistoryRoots {
        adr_dirs: vec!["decisions".into()],
        learnings: "learnings.md".into(),
        runs: "runs".into(),
    };
    history::index(&index, &root, &roots, true).unwrap();
    db.flush().unwrap();
    assert_eq!(resolve(&db, "adr:0019").unwrap(), Some("adr:0019".into()));
    assert_eq!(count(&db, "SELECT count(*) FROM recall_rows WHERE id LIKE 'adr:%'"), 1);
}
