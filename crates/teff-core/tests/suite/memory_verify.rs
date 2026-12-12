//! Citations re-checked on read: states per citation kind, the line hash, three stale reads archive a
//! code fact.

use crate::memory_support as support;

use std::path::PathBuf;
use std::sync::Arc;

use support::*;
use teff_core::memory::verify::{Cite, Verifier, line_hash, parse};
use teff_core::memory::{Memory, MemoryStore, MemoryType, NewMemory, Staleness, VerifyState};
use teff_store::Db;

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
    session(&db, "s1", None, "orchestrator");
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

    fn put(&self, content: &str, kind: MemoryType, sources: &[&str]) -> Memory {
        let mut n = NewMemory::new(content, kind);
        n.sources = sources.iter().map(|s| s.to_string()).collect();
        self.store.insert(&n).unwrap()
    }

    fn state(&self, m: &Memory) -> VerifyState {
        self.verifier.check_id(&format!("mem:{}", m.id)).unwrap()
    }

    fn get(&self, m: &Memory) -> Memory {
        self.store.get(&m.id).unwrap().unwrap()
    }

    fn sql(&self, sql: &'static str, arg: String) {
        self.db
            .write(move |tx| {
                tx.execute(sql, [arg])?;
                Ok(())
            })
            .unwrap();
    }

    fn recall_verify(&self, id: &str) -> String {
        self.db.flush().unwrap();
        let id = format!("mem:{id}");
        self.db
            .read(|c| Ok(c.query_row("SELECT verify FROM recall_rows WHERE id = ?1", [id], |r| r.get::<_, String>(0))?))
            .unwrap()
    }
}

#[test]
fn a_cited_line_is_hashed_at_write_and_a_changed_line_makes_the_memory_stale() {
    let r = rig();
    r.file("src/a.rs", "fn one() {}\n    fn two() {}  \nfn three() {}\n");
    let m = r.put("two lives in a.rs", MemoryType::Convention, &["src/a.rs:2", "src/a.rs", "src/a.rs:9"]);
    let sources = r.get(&m).sources;
    assert_eq!(sources[0], format!("src/a.rs:2#{}", line_hash("fn two() {}")));
    assert_eq!(sources[1], "src/a.rs", "a path alone has no line to hash");
    assert_eq!(sources[2], "src/a.rs:9", "a line the file lacks stays unhashed");
    assert_eq!(line_hash("  fn two() {} "), line_hash("fn two() {}"));
    assert_ne!(line_hash("fn two() {}"), line_hash("fn twos() {}"));
    let m = r.put("two lives in a.rs", MemoryType::Convention, &["src/a.rs:2"]);
    assert_eq!(r.state(&m), VerifyState::Verified);
    assert_eq!(r.recall_verify(&m.id), "verified");
    r.file("src/a.rs", "fn one() {}\nfn two_renamed() {}\nfn three() {}\n");
    assert_eq!(r.state(&m), VerifyState::Stale);
    assert_eq!(r.recall_verify(&m.id), "stale");
    r.file("src/a.rs", "fn one() {}\nfn two() {}\nfn three() {}\n");
    assert_eq!(r.state(&m), VerifyState::Verified, "the line came back");
}

#[test]
fn absorb_hashes_a_cited_line_too() {
    let r = rig();
    r.file("src/a.rs", "fn one() {}\n");
    let m = r.put("one is first", MemoryType::Fact, &["old"]);
    r.store.absorb(&m.id, &["src/a.rs:1".to_string()], 1.0).unwrap();
    assert_eq!(r.get(&m).sources, ["old".to_string(), format!("src/a.rs:1#{}", line_hash("fn one() {}"))]);
}

#[test]
fn each_citation_kind_resolves_or_goes_stale() {
    let r = rig();
    r.file("docs/decisions/0033-memory.md", "# 33\n");
    r.file("src/b.rs", "fn b() {}\n");
    decision(&r.db, "d1", "s1", 1, "use tabs", &[], 1);
    summary(&r.db, "s1", 1, "FAILURE", "it failed", &[], 2);
    r.db
        .write(|tx| {
            tx.execute("INSERT INTO commits (sha, subject, at) VALUES ('abc1234def5678', 'a commit', 3)", [])?;
            tx.execute("INSERT INTO index_files (path) VALUES ('src/b.rs')", [])?;
            tx.execute(
                "INSERT INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported)
                 VALUES ('sym-b', 'src/b.rs', 'b', 'b', 'function', 'fn b()', 1, 1, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let holds = [
        "dec:d1", "d1", "turn:s1:1", "s1:1", "commit:abc1234", "adr:0033", "adr:33", "src/b.rs", "md:src/b.rs", "sym:sym-b", "sym:b",
    ];
    for source in holds {
        let m = r.put("a memory", MemoryType::Convention, &[source]);
        assert_eq!(r.state(&m), VerifyState::Verified, "{source}");
    }
    let fails = [
        "dec:ghost", "turn:s1:9", "turn:ghost:1", "commit:abc12", "commit:fff1234", "adr:0099", "src/ghost.rs", "md:docs/ghost.md", "sym:ghost",
        "../outside.rs", "dec:",
    ];
    for source in fails {
        let m = r.put("a memory", MemoryType::Convention, &[source]);
        assert_eq!(r.state(&m), VerifyState::Stale, "{source}");
    }
    // Bare words that match no row, `init` and no sources judge nothing; one failing citation among good ones does.
    for source in ["old", "init"] {
        let m = r.put("a memory", MemoryType::Convention, &[source]);
        assert_eq!(r.state(&m), VerifyState::Unverified, "{source}");
    }
    assert_eq!(r.state(&r.put("a memory", MemoryType::Convention, &[])), VerifyState::Unverified);
    assert_eq!(r.state(&r.put("a memory", MemoryType::Convention, &["dec:d1", "dec:ghost"])), VerifyState::Stale);
    assert_eq!(r.state(&r.put("a memory", MemoryType::Convention, &["old", "dec:d1"])), VerifyState::Verified);
    // A symbol listed in the memory's `symbols` column counts as a citation.
    let mut n = NewMemory::new("a symbol memory", MemoryType::Fact);
    n.symbols = vec!["sym-b".into()];
    assert_eq!(r.state(&r.store.insert(&n).unwrap()), VerifyState::Verified);
    n.symbols = vec!["sym-gone".into()];
    assert_eq!(r.state(&r.store.insert(&n).unwrap()), VerifyState::Stale);
    // The rows of the index name things too.
    assert_eq!(r.verifier.check_id("dec:d1").unwrap(), VerifyState::Verified);
    assert_eq!(r.verifier.check_id("commit:abc1234").unwrap(), VerifyState::Verified);
    assert_eq!(r.verifier.check_id("commit:fff1234").unwrap(), VerifyState::Stale);
    assert!(r.verifier.check_id("mem:nosuchmemory").is_err());
    assert_eq!(parse("src/a.rs:4#0a1b"), Cite::Path { path: "src/a.rs".into(), line: Some(4), hash: Some("0a1b".into()) });
}

#[test]
fn a_code_fact_is_archived_after_three_consecutive_stale_reads_and_stays_searchable() {
    let r = rig();
    r.file("src/c.rs", "fn c() {}\n");
    let fact = r.put("c is in c.rs", MemoryType::Fact, &["src/c.rs"]);
    let convention = r.put("c lives in c.rs", MemoryType::Convention, &["src/c.rs"]);
    assert_eq!((r.state(&fact), r.state(&convention)), (VerifyState::Verified, VerifyState::Verified));
    std::fs::remove_file(r.repo.join("src/c.rs")).unwrap();
    for read in 1..=2 {
        assert_eq!(r.state(&fact), VerifyState::Stale, "read {read}");
        assert_eq!(r.get(&fact).staleness, Staleness::Fresh, "read {read}");
    }
    // A read that holds again resets the count.
    r.file("src/c.rs", "fn c() {}\n");
    assert_eq!(r.state(&fact), VerifyState::Verified);
    std::fs::remove_file(r.repo.join("src/c.rs")).unwrap();
    for _ in 0..2 {
        r.state(&fact);
    }
    assert_eq!(r.get(&fact).staleness, Staleness::Fresh, "the stale reads were not consecutive");
    assert_eq!(r.state(&fact), VerifyState::Stale);
    let archived = r.get(&fact);
    assert_eq!(archived.staleness, Staleness::Archived);
    assert_eq!(archived.content, "c is in c.rs", "archived, not deleted");
    for _ in 0..5 {
        r.state(&convention);
    }
    assert_eq!(r.get(&convention).staleness, Staleness::Fresh, "only a code fact is archived");
    assert!(r.get(&convention).deleted_at.is_none());
    // Still reachable through the index with the archived status.
    let index = teff_core::memory::recall::RecallIndex::new(r.db.clone(), Default::default());
    let q = teff_core::memory::recall::Query {
        words: vec!["c.rs".into()],
        filters: teff_core::memory::recall::Filters { kind: Some("memory".into()), status: Some("archived".into()), ..Default::default() },
        limit: 10,
        deep: false,
        content_only: false,
    };
    let hits = index.query(&q).unwrap();
    assert!(hits.iter().any(|h| h.id == format!("mem:{}", fact.id)), "{hits:?}");
}

/// A repo with one commit; the memories cite shas that exist only in git, never in the `commits` table.
fn git_rig() -> (Rig, Vec<String>) {
    let r = rig();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&r.repo).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.test"],
        vec!["config", "commit.gpgsign", "false"],
        vec!["config", "core.autocrlf", "false"],
    ] {
        run(&args);
    }
    let mut shas = Vec::new();
    for i in 0..10 {
        run(&["commit", "--allow-empty", "--quiet", "-m", &format!("commit {i}")]);
        shas.push(run(&["rev-parse", "HEAD"]));
    }
    (r, shas)
}

#[test]
fn a_session_verifier_checks_each_source_and_counts_each_stale_memory_once() {
    let (r, shas) = git_rig();
    let m = r.put("c is in the log", MemoryType::Fact, &[&format!("commit:{}", &shas[0][..12])]);
    let session = Verifier::new(r.db.clone(), r.repo.clone()).per_session(8);
    let id = format!("mem:{}", m.id);
    for _ in 0..3 {
        session.begin_prompt();
        assert_eq!(session.check_id(&id).unwrap(), VerifyState::Verified);
    }
    assert_eq!(session.git_runs(), 1, "two more prompts reuse the first answer");
    // A stale memory is counted once per session, not once per prompt.
    let gone = r.put("gone is gone", MemoryType::Fact, &["src/gone.rs"]);
    let gone_id = format!("mem:{}", gone.id);
    for _ in 0..5 {
        session.begin_prompt();
        assert_eq!(session.check_id(&gone_id).unwrap(), VerifyState::Stale);
    }
    assert_eq!(r.get(&gone).staleness, Staleness::Fresh, "five reads in one session are one stale read");
    for _ in 0..2 {
        let next = Verifier::new(r.db.clone(), r.repo.clone()).per_session(8);
        assert_eq!(next.check_id(&gone_id).unwrap(), VerifyState::Stale);
    }
    assert_eq!(r.get(&gone).staleness, Staleness::Archived, "the third session archives the fact");
}

#[test]
fn a_prompt_starts_at_most_eight_git_checks_and_the_rest_get_no_verdict_not_stale() {
    let (r, shas) = git_rig();
    let ids: Vec<String> = shas
        .iter()
        .enumerate()
        .map(|(i, sha)| format!("mem:{}", r.put(&format!("commit memory {i}"), MemoryType::Fact, &[&format!("commit:{}", &sha[..12])]).id))
        .collect();
    let session = Verifier::new(r.db.clone(), r.repo.clone()).per_session(8);
    session.begin_prompt();
    let states: Vec<VerifyState> = ids.iter().map(|id| session.check_id(id).unwrap()).collect();
    assert_eq!(session.git_runs(), 8);
    assert_eq!(states.iter().filter(|s| **s == VerifyState::Verified).count(), 8, "{states:?}");
    assert_eq!(states.iter().filter(|s| **s == VerifyState::Unverified).count(), 2, "{states:?}");
    assert!(!states.contains(&VerifyState::Stale));
    // The next prompt checks the two that were left, and the first eight cost nothing.
    session.begin_prompt();
    let states: Vec<VerifyState> = ids.iter().map(|id| session.check_id(id).unwrap()).collect();
    assert_eq!(session.git_runs(), 10);
    assert!(states.iter().all(|s| *s == VerifyState::Verified), "{states:?}");
}
