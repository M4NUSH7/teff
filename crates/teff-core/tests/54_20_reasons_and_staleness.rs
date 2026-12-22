//! A reason for a commit teff did not make, chosen from what teff already knows, and memories that go stale.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use teff_core::config::{RecallWeights, ReasonsConfig};
use teff_core::history::reasons;
use teff_core::index::CodeIndex;
use teff_core::memory::ids::mem_display;
use teff_core::memory::recall::{Query, RecallIndex};
use teff_core::memory::stale;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Decoded};
use teff_store::{Db, StoreKind, StorePaths};

const YES_ABOVE: f64 = 0.9;
const AT: i64 = 1_700_000_000_000;

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    memory: Arc<Db>,
    code: Arc<Db>,
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let paths = StorePaths::at(tmp.path().join("state"));
    let memory = Arc::new(Db::open(&paths.memory_db()).unwrap());
    let code = Arc::new(Db::open_as(&paths.code_db(), StoreKind::Code).unwrap());
    let w = World { _tmp: tmp, root, memory, code };
    sql(&w.memory, "INSERT INTO sessions (id, role, mode, output_style, title, created_at, updated_at) VALUES ('s1', 'orchestrator', 'auto', 'efficient', 't', 1, 1);
                    INSERT OR REPLACE INTO reason_state (key, value) VALUES ('since', '0')".into());
    w
}

fn sql(db: &Db, text: String) {
    db.write(move |tx| Ok(tx.execute_batch(&text)?)).unwrap();
}

fn count(db: &Db, text: &str) -> i64 {
    let text = text.to_string();
    db.read(move |c| Ok(c.query_row(&text, [], |r| r.get(0))?)).unwrap()
}

/// `(a, b, c)` of one row.
fn three(db: &Db, text: &str) -> (String, String, String) {
    let text = text.to_string();
    db.read(move |c| Ok(c.query_row(&text, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)).unwrap()
}

/// The full id of memory number `n`.
fn mid(n: u32) -> String {
    format!("0191abcdef012345678900000{n:07x}")
}

fn shown(n: u32, at: i64) -> String {
    mem_display(&mid(n), at)
}

impl World {
    fn memory_row(&self, n: u32, content: &str, at: i64, symbols: &str, sources: &str) {
        let id = mid(n);
        sql(&self.memory, format!(
            "INSERT INTO memories (id, content, type, created_at, updated_at, symbols, sources)
             VALUES ('{id}', '{content}', 'fact', {at}, {at}, '{symbols}', '{sources}')"
        ));
    }

    /// One scanned commit with its files and changed symbols.
    fn commit(&self, n: u8, at: i64, subject: &str, files: &[&str], symbols: &[&str]) -> String {
        let sha = format!("{n:02x}").repeat(20);
        let mut text = format!("INSERT INTO h_commits (sha, at, subject, files) VALUES ('{sha}', {at}, '{subject}', {});", files.len());
        for path in files {
            text.push_str(&format!("INSERT INTO h_files (sha, path, kind) VALUES ('{sha}', '{path}', 'modified');"));
        }
        for name in symbols {
            text.push_str(&format!(
                "INSERT INTO h_symbols (sha, path, qualified, kind, change) VALUES ('{sha}', '{}', '{name}', 'function', 'changed');",
                files[0]
            ));
        }
        sql(&self.code, text);
        sha
    }

    fn pass(&self, asker: &Asker, cfg: &ReasonsConfig) -> reasons::Pass {
        reasons::pass(&self.memory, &self.code, Some(asker), cfg, YES_ABOVE).unwrap()
    }
}

/// The card and the question texts of every request.
type Seen = Arc<Mutex<Vec<(String, Vec<String>)>>>;

fn yes() -> Answer {
    Answer { probabilities: vec![0.99], decoded: Decoded::Noul(true), checkpoint: "model-x".into(), cached: false }
}

/// A decision source that records each request and answers every question with `answer`.
fn scripted(answer: Answer) -> (Asker, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |_, card, questions| {
        log.lock().unwrap().push((card.text.clone(), questions.iter().map(|q| q.text.clone()).collect()));
        questions.iter().map(|_| answer.clone()).collect()
    }));
    (asker, seen)
}

/// The commit most tests ask about, with one memory that shares its symbol.
fn explained(w: &World) -> String {
    w.memory_row(1, "uploads retry with a backoff", AT - 10, r#"["upload_retry"]"#, "[]");
    w.commit(0xab, AT, "retry the upload with backoff", &["src/upload.rs"], &["upload_retry"])
}

#[test]
fn candidates_without_a_model() {
    let w = world();
    let sha = w.commit(0xab, AT, "retry the upload with backoff", &["src/upload.rs"], &["upload_retry"]);
    w.memory_row(1, "an older note on the function", AT - 100, r#"["upload_retry"]"#, "[]");
    w.memory_row(2, "a newer note on the function", AT - 50, r#"["upload_retry"]"#, "[]");
    w.memory_row(3, "a note on the file", AT - 10, "[]", r#"["src/upload.rs:3"]"#);
    w.memory_row(4, "the upload retry waits with backoff", AT - 1, "[]", "[]");
    w.memory_row(5, "the upload is logged", AT - 1, "[]", "[]");
    let found = reasons::candidates(&w.memory, &w.code, &sha).unwrap();
    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
    let want = [shown(2, AT - 50), shown(1, AT - 100), shown(3, AT - 10), shown(4, AT - 1)];
    assert_eq!(ids, want.iter().map(String::as_str).collect::<Vec<_>>(), "symbol, then path, then keywords; newer first");

    for n in 6..12 {
        w.memory_row(n, "another note on the function", AT - 200, r#"["upload_retry"]"#, "[]");
    }
    assert_eq!(reasons::candidates(&w.memory, &w.code, &sha).unwrap().len(), 6);
}

#[test]
fn no_candidate_sends_nothing() {
    let w = world();
    let sha = w.commit(0xcd, AT, "tidy the changelog", &["CHANGELOG.md"], &[]);
    let (asker, seen) = scripted(yes());
    let done = w.pass(&asker, &ReasonsConfig::default());
    assert_eq!((done.recorded, done.asked), (1, 0), "{done:?}");
    assert!(seen.lock().unwrap().is_empty(), "no request");
    let (commit, reason, origin) = three(&w.memory, "SELECT commit_sha, reason, origin FROM reasons");
    assert_eq!((commit, reason.as_str(), origin.as_str()), (sha, "tidy the changelog", "recorded"));
}

#[test]
fn the_request_has_no_diff_and_no_content() {
    let w = world();
    let files: Vec<String> = (0..12).map(|i| format!("src/file_{i:02}.rs")).collect();
    let symbols: Vec<String> = (0..12).map(|i| format!("changed_{i:02}")).collect();
    let sha = w.commit(
        0xab,
        AT,
        "move the retry",
        &files.iter().map(String::as_str).collect::<Vec<_>>(),
        &symbols.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    w.memory_row(1, "why the retry moved", AT - 10, r#"["changed_00"]"#, "[]");
    for path in &files {
        std::fs::write(w.root.join(path), "// MARKER_IN_FILE\n").unwrap();
    }
    sql(&w.code, format!("INSERT INTO h_hunks (sha, path, text, at) VALUES ('{sha}', 'src/file_00.rs', '+MARKER_IN_DIFF', {AT})"));
    let (asker, seen) = scripted(yes());
    w.pass(&asker, &ReasonsConfig::default());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one request");
    let (card, questions) = &seen[0];
    assert!(card.contains("move the retry"), "{card}");
    let paths = files.iter().filter(|p| card.contains(p.as_str())).count();
    let names = symbols.iter().filter(|s| card.contains(s.as_str())).count();
    assert!((1..=8).contains(&paths) && (1..=8).contains(&names), "{paths} paths, {names} symbols:\n{card}");
    assert_eq!(questions.len(), 1, "one question per candidate");
    assert!(questions[0].contains("Does this explain the change?") && questions[0].contains("why the retry moved"), "{questions:?}");
    let body = format!("{card}{}", questions.join(" "));
    assert!(!body.contains("MARKER"), "{body}");
}

#[test]
fn yes_gives_an_inferred_link() {
    let w = world();
    let sha = explained(&w);
    let (asker, _) = scripted(yes());
    let done = w.pass(&asker, &ReasonsConfig::default());
    assert_eq!(done.asked, 1, "{done:?}");
    let (from, to, origin) = three(&w.memory, "SELECT from_id, to_id, origin FROM links WHERE rel = 'explains'");
    assert!(from.starts_with("mem:"), "{from}");
    assert_eq!(to, format!("commit:{sha}"), "the full hash is stored");
    assert!(origin.strip_prefix("inferred:").is_some_and(|m| !m.is_empty()), "{origin}");
    let (reason, cites, reason_origin) = three(&w.memory, "SELECT reason, cites, origin FROM reasons");
    let id = shown(1, AT - 10);
    assert!(reason.contains("retry the upload with backoff") && reason.contains(&id), "{reason}");
    assert!(reason.chars().count() <= 200);
    assert!(cites.contains(&id), "{cites}");
    assert_eq!(reason_origin, origin);
    let evidence: String = w
        .memory
        .read(|c| Ok(c.query_row("SELECT evidence FROM links WHERE rel = 'explains'", [], |r| r.get(0))?))
        .unwrap();
    assert!(evidence.contains(&id), "{evidence}");
}

/// Two unsure passes, then one with a yes beside an unsure answer: the cited reason stays.
fn a_yes_on_the_last_unsure_pass_is_kept(cfg: &ReasonsConfig, since: i64) {
    let w = world();
    explained(&w);
    w.memory_row(2, "another note on the function", AT - 20, r#"["upload_retry"]"#, "[]");
    sql(&w.memory, format!("UPDATE reason_state SET value = '{since}' WHERE key = 'since'"));
    let unsure = Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: String::new(), cached: false };
    let (all_unsure, _) = scripted(unsure.clone());
    for _ in 0..2 {
        assert_eq!(w.pass(&all_unsure, cfg).asked, 1);
    }
    let mixed = Asker::scripted(Arc::new(move |_, _, questions| {
        (0..questions.len()).map(|i| if i == 0 { yes() } else { unsure.clone() }).collect()
    }));
    assert_eq!(w.pass(&mixed, cfg).asked, 1);
    let (_, cites, origin) = three(&w.memory, "SELECT reason, cites, origin FROM reasons");
    assert!(origin.starts_with("inferred:"), "{origin}");
    assert!(cites.contains("mem:"), "{cites}");
}

#[test]
fn a_cited_reason_is_kept_when_the_tries_run_out() {
    a_yes_on_the_last_unsure_pass_is_kept(&ReasonsConfig::default(), 0);
}

#[test]
fn a_cited_reason_of_an_old_commit_is_kept_when_the_tries_run_out() {
    let cfg = ReasonsConfig { backfill: true, backfill_tokens: 1_000_000, ..ReasonsConfig::default() };
    a_yes_on_the_last_unsure_pass_is_kept(&cfg, AT + 1);
}

#[test]
fn an_answer_outside_the_candidates_is_dropped() {
    let w = world();
    explained(&w);
    let outside = Answer { probabilities: vec![1.0], decoded: Decoded::Choice(9), checkpoint: "model-x".into(), cached: false };
    let (asker, _) = scripted(outside);
    let done = w.pass(&asker, &ReasonsConfig::default());
    assert_eq!((done.asked, done.dropped), (1, 1), "{done:?}");
    assert_eq!(count(&w.memory, "SELECT count(*) FROM links WHERE rel = 'explains'"), 0);
    assert_eq!(count(&w.memory, "SELECT count(*) FROM reasons WHERE origin LIKE 'inferred:%'"), 0);
}

#[test]
fn recorded_is_never_replaced() {
    let w = world();
    let kept = explained(&w);
    sql(&w.memory, format!("INSERT INTO reasons (commit_sha, reason, origin, created_at) VALUES ('{kept}', 'said by hand', 'recorded', 1)"));
    let (asker, _) = scripted(yes());
    w.pass(&asker, &ReasonsConfig::default());
    assert_eq!(three(&w.memory, "SELECT reason, origin, commit_sha FROM reasons").0, "said by hand");

    let later = w.commit(0xcd, AT + 1, "retry the upload twice", &["src/upload.rs"], &["upload_retry"]);
    w.pass(&asker, &ReasonsConfig::default());
    let row = format!("SELECT origin, reason, commit_sha FROM reasons WHERE commit_sha = '{later}'");
    assert!(three(&w.memory, &row).0.starts_with("inferred:"), "guessed first");

    sql(&w.memory, format!(
        "INSERT INTO links (from_id, rel, to_id, origin, created_at) VALUES ('change:c1', 'committed-in', 'commit:{later}', 'recorded', 1);
         INSERT INTO links (from_id, rel, to_id, origin, created_at) VALUES ('change:c1', 'made-by', 'turn:s1:2', 'recorded', 1)"
    ));
    w.pass(&asker, &ReasonsConfig::default());
    let (origin, reason, _) = three(&w.memory, &row);
    assert_eq!((origin.as_str(), reason.as_str()), ("recorded", "retry the upload twice"));
}

#[test]
fn only_new_commits_and_the_backfill_cap() {
    let w = world();
    w.memory_row(1, "uploads retry with a backoff", 1, r#"["upload_retry"]"#, "[]");
    for n in 1..=5u8 {
        w.commit(n, AT + i64::from(n), &format!("old change {n}"), &["src/upload.rs"], &["upload_retry"]);
    }
    w.commit(9, AT + 100, "new change", &["src/upload.rs"], &["upload_retry"]);
    sql(&w.memory, format!("UPDATE reason_state SET value = '{}' WHERE key = 'since'", AT + 50));
    let (asker, seen) = scripted(yes());
    w.pass(&asker, &ReasonsConfig::default());
    assert_eq!(seen.lock().unwrap().len(), 1, "only the commit after the store was made");

    let small = ReasonsConfig { backfill: true, backfill_tokens: 1, ..ReasonsConfig::default() };
    w.pass(&asker, &small);
    {
        let seen = seen.lock().unwrap();
        assert!(seen.len() <= 2, "the cap stops the pass: {} requests", seen.len());
        if let Some((card, _)) = seen.get(1) {
            assert!(card.contains("old change 5"), "newest first: {card}");
        }
    }
    let large = ReasonsConfig { backfill: true, backfill_tokens: 100_000, ..ReasonsConfig::default() };
    w.pass(&asker, &large);
    assert_eq!(seen.lock().unwrap().len(), 6, "each commit is asked once");
}

#[test]
fn off_sends_nothing() {
    let w = world();
    explained(&w);
    let (asker, seen) = scripted(yes());
    let off = ReasonsConfig { model: "off".into(), ..ReasonsConfig::default() };
    w.pass(&asker, &off);
    assert!(seen.lock().unwrap().is_empty(), "off");
    let w = world();
    explained(&w);
    w.pass(&asker, &ReasonsConfig::default());
    assert_eq!(seen.lock().unwrap().len(), 1, "the default asks");
}

/// Writes `src/auth.rs`, indexes it and pins memory `n` to its `login`.
fn pinned(w: &World, index: &CodeIndex, n: u32) -> String {
    let id = index.find("login", 1).unwrap()[0].id.0.clone();
    w.memory_row(n, "login checks the password", AT, &format!(r#"["{id}"]"#), "[]");
    stale::pin(&w.memory, &w.code, &w.root, &mid(n), std::slice::from_ref(&id));
    id
}

const LOGIN: &str = "pub fn login() -> bool {\n    true\n}\n";

fn indexed(w: &World) -> CodeIndex {
    std::fs::write(w.root.join("src/auth.rs"), LOGIN).unwrap();
    let index = CodeIndex::open(w.code.clone(), w.root.clone()).unwrap();
    index.ensure().unwrap();
    index
}

/// Rewrites the file, reindexes and checks; whether memory `n` is stale afterwards.
fn stale_after(w: &World, index: &CodeIndex, n: u32, text: &str) -> bool {
    std::fs::write(w.root.join("src/auth.rs"), text).unwrap();
    index.ensure().unwrap();
    stale::check(&w.memory, &w.code, &w.root);
    count(&w.memory, &format!("SELECT count(*) FROM memories WHERE id = '{}' AND stale_since IS NOT NULL", mid(n))) == 1
}

#[test]
fn a_changed_symbol_makes_its_memory_stale() {
    let w = world();
    let index = indexed(&w);
    pinned(&w, &index, 1);
    let above = format!("// checks the password\n{LOGIN}");
    assert!(!stale_after(&w, &index, 1, &above), "a comment above changes nothing");
    assert!(stale_after(&w, &index, 1, "pub fn login() -> bool {\n    false\n}\n"), "the body changed");

    let w = world();
    let index = indexed(&w);
    pinned(&w, &index, 1);
    assert!(stale_after(&w, &index, 1, "pub fn logout() {}\n"), "the symbol is gone");
}

#[test]
fn stale_ranks_below_fresh_and_is_marked() {
    let w = world();
    let index = indexed(&w);
    pinned(&w, &index, 2);
    w.memory_row(1, "login checks the password", AT - 1, "[]", "[]");
    assert!(stale_after(&w, &index, 2, "pub fn login() -> bool {\n    false\n}\n"));
    let recall = RecallIndex::new(w.memory.clone(), RecallWeights::default());
    let query = Query { words: vec!["login".into(), "password".into()], limit: 5, ..Query::default() };
    let hits = recall.query(&query).unwrap();
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert!(hits[1].id.ends_with(&mid(2)[26..]) && !hits[1].line.is_empty(), "the stale one is last: {hits:?}");
    assert!(hits[1].line.contains("stale") && !hits[0].line.contains("stale"), "{hits:?}");
}

#[test]
fn fresh_again() {
    let w = world();
    let index = indexed(&w);
    let id = pinned(&w, &index, 1);
    let changed = "pub fn login() -> bool {\n    false\n}\n";
    assert!(stale_after(&w, &index, 1, changed));
    assert!(!stale_after(&w, &index, 1, LOGIN), "the body is back");

    assert!(stale_after(&w, &index, 1, changed));
    stale::pin(&w.memory, &w.code, &w.root, &mid(1), std::slice::from_ref(&id));
    assert!(!stale_after(&w, &index, 1, changed), "saved again against the new body");
}
