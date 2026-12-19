//! Every record has one typed id that never changes, and one place answers what is linked to it.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use teff_core::links::blob::{ObjectFormat, blob_of, object_format};
use teff_core::links::{self, Link, Origin, Relation, resolve};
use teff_core::memory::ids::parse;
use teff_store::Db;

const SHA_A: &str = "abcde11111111111111111111111111111111111";
const SHA_B: &str = "abcde22222222222222222222222222222222222";
const M1: &str = "0191abcdef0123456789abcdef000001";
const M2: &str = "0191abcdef0123456789abcdef000002";
const M3: &str = "0191abcdef0123456789abcdef000003";
const M4: &str = "0191abcdef0123456789abcdef000004";
const M5: &str = "0191abcdef0123456789abcdef000005";
const M6: &str = "0191abcdef0123456789abcdef000006";

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn sql(db: &Db, text: String) {
    db.write(move |tx| Ok(tx.execute_batch(&text)?)).unwrap();
}

fn memory(db: &Db, id: &str, content: &str, extra: &[(&str, &str)]) {
    let (mut columns, mut values) = (String::new(), String::new());
    for (column, value) in extra {
        columns.push_str(&format!(", {column}"));
        values.push_str(&format!(", '{value}'"));
    }
    sql(db, format!(
        "INSERT INTO memories (id, content, type, created_at, updated_at{columns}) VALUES ('{id}', '{content}', 'fact', 1, 1{values})"
    ));
}

fn commit(db: &Db, sha: &str, subject: &str) {
    let short = &sha[..8];
    sql(db, format!(
        "INSERT INTO commits (sha, session_id, turn, decision_id, subject, at) VALUES ('{sha}', 's1', 2, 'd1', '{subject}', 1);
         INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
         SELECT 'commit:{short}', 'commit', 1, 1, NULL, 'harness', 'unchecked', '{sha}', '{subject}', '', '', '', '', ''"
    ));
}

/// A repository with one tracked file and a memory store holding a session and a decision.
fn world() -> (tempfile::TempDir, Db) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("src/retry.rs"), "fn retry() {}\n").unwrap();
    git(&root, &["add", "src/retry.rs"]);
    let db = Db::open(&tmp.path().join("memory.teffdb")).unwrap();
    sql(&db, "INSERT INTO sessions (id, role, mode, output_style, title, created_at, updated_at) VALUES ('s1', 'orchestrator', 'auto', 'efficient', 'first', 1, 1);
              INSERT INTO decisions (id, session_id, turn, input, created_at, updated_at) VALUES ('d1', 's1', 2, 'use a backoff', 1, 1)".into());
    (tmp, db)
}

fn link(from: &str, rel: Relation, to: &str, origin: Origin, evidence: &[&str]) -> Link {
    Link {
        from: from.into(),
        rel,
        to: to.into(),
        origin,
        evidence: evidence.iter().map(|e| (*e).to_owned()).collect(),
        at: 1,
    }
}

fn add(db: &Db, link: Link) -> teff_store::Result<()> {
    db.write(move |tx| links::add(tx, &link))
}

/// Whether `id` has a `rel` link whose other end mentions `other`.
fn linked(db: &Db, id: &str, rel: Relation, other: &str) -> bool {
    let found = links::of(db, id).unwrap();
    found.iter().any(|l| l.rel == rel && (if l.from == id { &l.to } else { &l.from }).contains(other))
}

#[test]
fn new_id_kinds_are_read() {
    for id in ["b:ab12cd34", "f:src/retry.rs", "src:0191abcd", "tag:retry", "agent:scout:0191abcd", "c:abcde111"] {
        assert!(parse(id).is_some(), "{id}");
    }
    assert_eq!(parse("c:abcde111"), parse("commit:abcde111"));
}

#[test]
fn blob_id_equals_git() {
    for (flag, format, width) in [
        ("--object-format=sha1", ObjectFormat::Sha1, 40),
        ("--object-format=sha256", ObjectFormat::Sha256, 64),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q", flag]);
        assert_eq!(object_format(tmp.path()), format);
        for (name, bytes) in [("a", &b"hello\n"[..]), ("b", &b"\x00\x01\r\n"[..]), ("empty", &b""[..])] {
            std::fs::write(tmp.path().join(name), bytes).unwrap();
            let want = git(tmp.path(), &["hash-object", "--no-filters", name]);
            assert_eq!(want.len(), width);
            assert_eq!(blob_of(bytes, format), want, "{name}");
        }
    }
}

#[test]
fn resolve_by_full_id_prefix_path_tag_text() {
    let (tmp, db) = world();
    let root = tmp.path().join("repo");
    memory(&db, M1, "retry uses exponential backoff", &[("sot_tags", r#"["retry"]"#)]);
    commit(&db, SHA_A, "add the backoff");
    let found = |text: &str| resolve(&db, &root, text).unwrap();
    let has = |got: &[String], end: &str| got.iter().any(|id| id.ends_with(end));
    let full = found(&format!("mem:{M1}"));
    assert!(has(&full, &M1[26..]), "full id: {full:?}");
    let prefix = found("commit:abcd");
    assert!(prefix.iter().any(|id| id.starts_with("commit:abcde111")), "prefix: {prefix:?}");
    let path = found("src/retry.rs");
    assert!(path.iter().any(|id| id == "f:src/retry.rs"), "path: {path:?}");
    let tag = found("tag:retry");
    assert!(tag.iter().any(|id| id == "tag:retry") || has(&tag, &M1[26..]), "tag: {tag:?}");
    let text = found("exponential backoff");
    assert!(has(&text, &M1[26..]), "text: {text:?}");
}

#[test]
fn an_ambiguous_prefix_lists_both() {
    let (tmp, db) = world();
    commit(&db, SHA_A, "first");
    commit(&db, SHA_B, "second");
    let got = resolve(&db, &tmp.path().join("repo"), "commit:abcde").unwrap();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().any(|id| id.starts_with("commit:abcde111")) && got.iter().any(|id| id.starts_with("commit:abcde222")));
}

#[test]
fn links_all_shows_old_columns() {
    let (_tmp, db) = world();
    memory(&db, M2, "older", &[]);
    memory(&db, M1, "merged the older one", &[]);
    memory(&db, M4, "replaced", &[]);
    memory(&db, M3, "replacement", &[("supersedes", M4)]);
    memory(&db, M5, "from a decision", &[("sources", r#"["d1"]"#)]);
    memory(&db, M6, "about a symbol", &[("symbols", r#"["abc12345"]"#)]);
    sql(&db, format!("INSERT INTO memory_links (source_id, target_id, kind, created_at) VALUES ('{M1}', '{M2}', 'supersedes', 1)"));
    commit(&db, SHA_A, "add the backoff");
    let id = |raw: &str| format!("mem:{raw}");
    assert!(linked(&db, &id(M1), Relation::Supersedes, M2), "memory_links");
    assert!(linked(&db, &id(M3), Relation::Supersedes, M4), "memories.supersedes");
    let sources = links::of(&db, &id(M5)).unwrap();
    assert!(sources.iter().any(|l| l.from.contains("d1") || l.to.contains("d1")), "memories.sources: {sources:?}");
    assert!(linked(&db, &id(M6), Relation::Cites, "sym:abc12345"), "memories.symbols");
    let commit_id = format!("commit:{SHA_A}");
    assert!(linked(&db, &commit_id, Relation::CommittedIn, "s1"), "commits.session_id and turn");
    assert!(linked(&db, &commit_id, Relation::DecidedBy, "d1"), "commits.decision_id");

    sql(&db, "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50000)
              INSERT INTO links (from_id, rel, to_id, origin, created_at) SELECT 'f:' || i, 'read', 'turn:s1:' || i, 'recorded', 1 FROM n".into());
    db.flush().unwrap();
    let started = Instant::now();
    assert_eq!(links::of(&db, "f:25000").unwrap().len(), 1);
    assert!(started.elapsed() < Duration::from_millis(50), "{:?}", started.elapsed());
}

#[test]
fn recorded_beats_inferred() {
    let (_tmp, db) = world();
    let recorded = link("f:a", Relation::Explains, "dec:d1", Origin::Recorded, &[]);
    add(&db, recorded.clone()).unwrap();
    add(&db, recorded.clone()).unwrap();
    add(&db, link("f:a", Relation::Explains, "dec:d1", Origin::Inferred("m".into()), &["turn:s1:2"])).unwrap();
    assert_eq!(links::of(&db, "f:a").unwrap(), [recorded]);
}

#[test]
fn ids_never_change() {
    let (tmp, db) = world();
    let root = tmp.path().join("repo");
    memory(&db, M1, "retry uses backoff", &[]);
    let ids = [format!("mem:{M1}"), "dec:d1".to_owned()];
    let names = |id: &str| resolve(&db, &root, id).unwrap();
    let before: Vec<Vec<String>> = ids.iter().map(|id| names(id)).collect();
    assert!(before.iter().all(|found| found.len() == 1), "{before:?}");
    sql(&db, format!("UPDATE memories SET content = 'retry waits longer each time', updated_at = 2 WHERE id = '{M1}';
                      UPDATE decisions SET understanding = 'backoff', updated_at = 2 WHERE id = 'd1';
                      UPDATE sessions SET title = 'renamed', updated_at = 2 WHERE id = 's1'"));
    let after: Vec<Vec<String>> = ids.iter().map(|id| names(id)).collect();
    assert_eq!(after, before);
}

#[test]
fn an_inferred_link_names_its_evidence() {
    let (_tmp, db) = world();
    let bare = link("f:a", Relation::Explains, "dec:d1", Origin::Inferred("m".into()), &[]);
    assert!(add(&db, bare).is_err(), "no evidence, no link");
    let backed = link("f:a", Relation::Explains, "dec:d1", Origin::Inferred("m".into()), &["turn:s1:2"]);
    add(&db, backed.clone()).unwrap();
    assert_eq!(links::of(&db, "dec:d1").unwrap(), [backed]);
}
