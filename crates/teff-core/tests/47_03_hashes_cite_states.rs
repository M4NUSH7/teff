//! Content hash, why, file hash and citation states of a memory (47-03).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::PathBuf;
use std::sync::Arc;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::hash::norm_sha;
use teff_core::memory::recall::RecallIndex;
use teff_core::memory::verify::{CiteState, Verifier, cite_state, line_hash};
use teff_core::memory::{
    ImportContext, Memory, MemoryStore, MemoryType, NewMemory, Staleness, VerifyState, export_jsonl, import_jsonl,
};
use teff_core::sha::sha256_hex;
use teff_store::Db;

const THREE_LINES: &str = "fn one() {}\nfn two() {}\nfn three() {}\n";

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    repo: PathBuf,
    store: Arc<MemoryStore>,
    verifier: Verifier,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let store = Arc::new(MemoryStore::new(db.clone()).with_root(repo.clone()));
    let verifier = Verifier::new(db.clone(), repo.clone());
    Rig { _tmp: tmp, db, repo, store, verifier }
}

impl Rig {
    fn file(&self, rel: &str, text: &str) {
        let path = self.repo.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn put(&self, content: &str, sources: &[&str], why: Option<&str>) -> Memory {
        let mut n = NewMemory::new(content, MemoryType::Convention);
        n.sources = sources.iter().map(|s| s.to_string()).collect();
        n.why = why.map(str::to_string);
        self.store.insert(&n).unwrap()
    }

    fn get(&self, m: &Memory) -> Memory {
        self.store.get(&m.id).unwrap().unwrap()
    }

    fn recall_body(&self, id: &str) -> String {
        self.db.flush().unwrap();
        let id = format!("mem:{id}");
        self.db
            .read(|c| Ok(c.query_row("SELECT body FROM recall_rows WHERE id = ?1", [id], |r| r.get::<_, String>(0))?))
            .unwrap()
    }
}

#[test]
fn norm_sha_ignores_case_and_spacing_and_is_64_hex() {
    let a = norm_sha("Use  Sqlite");
    assert_eq!(a, norm_sha("use sqlite"));
    assert_eq!(a, norm_sha("  USE\tSQLite\n"));
    assert_eq!(a, sha256_hex(b"use sqlite"));
    assert_eq!(a.len(), 64);
    assert!(a.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_ne!(a, norm_sha("use postgres"));
}

#[test]
fn insert_stores_why_norm_sha_and_file_sha() {
    let r = rig();
    r.file("src/a.rs", "fn one() {}\nfn two() {}\n");
    let m = r.put("two lives in a.rs", &["src/a.rs:2"], Some("the store reads it on start"));
    for got in [m.clone(), r.get(&m)] {
        assert_eq!(got.why.as_deref(), Some("the store reads it on start"));
        assert_eq!(got.norm_sha, Some(norm_sha("two lives in a.rs")));
        assert_eq!(got.file_sha, Some(sha256_hex(b"fn one() {}\nfn two() {}\n")));
    }
    let given = {
        let mut n = NewMemory::new("another fact about a.rs", MemoryType::Fact);
        n.sources = vec!["src/a.rs".into()];
        n.file_sha = Some("0".repeat(64));
        r.store.insert(&n).unwrap()
    };
    assert_eq!(given.file_sha, Some("0".repeat(64)), "a given hash is kept");
    let unread = r.put("a fact about a missing file", &["src/missing.rs"], None);
    assert_eq!(unread.file_sha, None, "an unreadable file leaves it NULL");
    assert!(unread.norm_sha.is_some());
}

#[test]
fn why_rules() {
    let r = rig();
    let long = "x".repeat(201);
    let mut n = NewMemory::new("a fact with a long reason", MemoryType::Fact);
    n.why = Some(long);
    let err = r.store.insert(&n).unwrap_err();
    assert_eq!(err.to_string(), "a why is at most 200 characters; this one has 201");
    n.why = Some("   ".into());
    let err = r.store.insert(&n).unwrap_err();
    assert_eq!(err.to_string(), "a why cannot be empty");
    n.why = Some("y".repeat(200));
    assert!(r.store.insert(&n).is_ok(), "200 characters fit");
}

#[test]
fn recall_body_holds_why_through_trigger_and_refresh() {
    let r = rig();
    let m = r.put("sqlite holds the store", &[], Some("the lead asked for one file"));
    assert_eq!(r.recall_body(&m.id), "the lead asked for one file", "after the insert trigger");
    let index = RecallIndex::new(r.db.clone(), RecallWeights::default());
    index.reindex(true).unwrap();
    assert_eq!(r.recall_body(&m.id), "the lead asked for one file", "after a full refresh");
    let bare = r.put("a memory with no reason", &[], None);
    assert_eq!(r.recall_body(&bare.id), "");
}

#[test]
fn cite_state_current_moved_changed_gone() {
    let r = rig();
    r.file("src/a.rs", THREE_LINES);
    let source = format!("src/a.rs:2#{}", line_hash("fn two() {}"));
    assert_eq!(cite_state(&r.repo, &source, None), CiteState::Current);
    r.file("src/a.rs", &format!("// new\n// lines\n{THREE_LINES}"));
    assert_eq!(cite_state(&r.repo, &source, None), CiteState::Moved);
    r.file("src/a.rs", "fn one() {}\nfn two_renamed() {}\nfn three() {}\n");
    assert_eq!(cite_state(&r.repo, &source, None), CiteState::Changed);
    std::fs::remove_file(r.repo.join("src/a.rs")).unwrap();
    assert_eq!(cite_state(&r.repo, &source, None), CiteState::Gone);
    assert_eq!(cite_state(&r.repo, "src/missing.rs", None), CiteState::Gone);
    assert_eq!(cite_state(&r.repo, "dec:abc", None), CiteState::Current, "a citation that is not a path");

    r.file("src/b.rs", "one\n");
    let sha = sha256_hex(b"one\n");
    assert_eq!(cite_state(&r.repo, "src/b.rs", Some(&sha)), CiteState::Current);
    assert_eq!(cite_state(&r.repo, "src/b.rs", None), CiteState::Current, "no stored hash, nothing to compare");
    r.file("src/b.rs", "two\n");
    assert_eq!(cite_state(&r.repo, "src/b.rs", Some(&sha)), CiteState::Changed);
    assert_eq!(CiteState::Moved.as_str(), "moved");
    assert_eq!(CiteState::Gone.as_str(), "gone");
}

#[test]
fn changed_file_marks_stale_and_keeps_the_row() {
    let r = rig();
    r.file("src/a.rs", THREE_LINES);
    let m = r.put("a.rs holds the three functions", &["src/a.rs"], None);
    assert_eq!(r.verifier.check_id(&format!("mem:{}", m.id)).unwrap(), VerifyState::Verified);
    r.file("src/a.rs", "fn one() {}\nfn other() {}\n");
    assert_eq!(r.verifier.cite_state_of(&r.get(&m)), CiteState::Changed);
    assert_eq!(r.verifier.check_id(&format!("mem:{}", m.id)).unwrap(), VerifyState::Stale);
    let kept = r.get(&m);
    assert_eq!(kept.deleted_at, None, "the row is not deleted");
    assert_eq!(kept.staleness, Staleness::Fresh, "the row is not archived");
    assert_eq!(kept.verify, VerifyState::Stale);
    std::fs::remove_file(r.repo.join("src/a.rs")).unwrap();
    assert_eq!(r.verifier.cite_state_of(&r.get(&m)), CiteState::Gone);
    assert_eq!(r.verifier.check_id(&format!("mem:{}", m.id)).unwrap(), VerifyState::Stale);
    assert!(r.store.get(&m.id).unwrap().is_some());
}

#[test]
fn moved_line_is_verified() {
    let r = rig();
    r.file("src/a.rs", THREE_LINES);
    let m = r.put("two lives in a.rs", &["src/a.rs:2"], None);
    r.file("src/a.rs", &format!("// above\n// above\n{THREE_LINES}"));
    assert_eq!(r.verifier.cite_state_of(&r.get(&m)), CiteState::Moved);
    assert_eq!(r.verifier.check_id(&format!("mem:{}", m.id)).unwrap(), VerifyState::Verified);
    let none = r.put("a memory that cites nothing", &[], None);
    assert_eq!(r.verifier.cite_state_of(&r.get(&none)), CiteState::Current);
}

#[test]
fn export_import_round_trip_keeps_why_and_file_sha() {
    let r = rig();
    r.file("src/a.rs", THREE_LINES);
    let m = r.put("two lives in a.rs", &["src/a.rs:2"], Some("a reader found it there"));
    let text = export_jsonl(&r.store, "round").unwrap();
    assert!(text.contains("\"why\"") && text.contains("\"file_sha\""), "{text}");

    let (_tmp, db) = open_db();
    let other = MemoryStore::new(db.clone());
    let report = import_jsonl(&other, &text, &ImportContext::for_project(&other, None)).unwrap();
    assert_eq!(report.added, 1);
    let got = other.list(&Default::default()).unwrap().remove(0);
    assert_eq!(got.why.as_deref(), Some("a reader found it there"));
    assert_eq!(got.file_sha, r.get(&m).file_sha);
    assert!(got.file_sha.is_some());
    assert_eq!(got.norm_sha, Some(norm_sha("two lives in a.rs")), "the hash is recomputed");

    let old = "{\"teff_memory\":1,\"project\":\"old\"}\n{\"content\":\"an old export fact\",\"type\":\"fact\"}\n";
    let report = import_jsonl(&other, old, &ImportContext::for_project(&other, None)).unwrap();
    assert_eq!(report.added, 1);
    let found = other
        .list(&Default::default())
        .unwrap()
        .into_iter()
        .find(|m| m.content == "an old export fact")
        .unwrap();
    assert_eq!((found.why, found.file_sha), (None, None));
    assert_eq!(found.norm_sha, Some(norm_sha("an old export fact")));
}

#[test]
fn backfill_fills_null_norm_sha() {
    let r = rig();
    r.db
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO memories (id, content, type, sources, created_at, updated_at)
                   VALUES ('m1', 'Use  Sqlite', 'fact', '[]', 1, 1),
                          ('m2', 'prefer tabs', 'fact', '[]', 2, 2),
                          ('m3', 'keep ids short', 'fact', '[]', 3, 3);
                 INSERT INTO memories (id, content, type, sources, created_at, updated_at, deleted_at)
                   VALUES ('m4', 'a removed row', 'fact', '[]', 4, 4, 5);",
            )?;
            Ok(())
        })
        .unwrap();
    r.db.flush().unwrap();
    assert_eq!(r.store.backfill_norm_sha().unwrap(), 3, "live rows only");
    for (id, content) in [("m1", "use sqlite"), ("m2", "prefer tabs"), ("m3", "keep ids short")] {
        assert_eq!(r.store.get(id).unwrap().unwrap().norm_sha, Some(norm_sha(content)), "{id}");
    }
    assert_eq!(r.store.get("m4").unwrap().unwrap().norm_sha, None);
    assert_eq!(r.store.backfill_norm_sha().unwrap(), 0, "a second call finds nothing to fill");
}
