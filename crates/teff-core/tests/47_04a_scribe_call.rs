//! The scribe call: span loading, reply validation and storing one row per decision (47-04a).

#[path = "suite/memory_support.rs"]
mod support;

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use support::*;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::memory::hash::norm_sha;
use teff_core::memory::scribe::{self, ScribeError, ScribeReport, ScribeRow, ScribeSpan, SpanPrompt};
use teff_core::memory::{Filter, Memory, MemoryStore, MemoryType, NewMemory, RunMark, Trust, VerifyState};
use teff_core::protocol::SessionId;
use teff_gate::judge::Redactor;
use teff_store::Db;

fn known(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn reply(rows: serde_json::Value) -> String {
    json!({ "rows": rows }).to_string()
}

fn one_row(kind: &str, content: &str, why: serde_json::Value, supersedes: serde_json::Value) -> serde_json::Value {
    json!({ "type": kind, "content": content, "why": why, "supersedes": supersedes })
}

fn parse(rows: serde_json::Value) -> Result<Vec<ScribeRow>, String> {
    scribe::parse_reply(&reply(rows), &known(&["m1", "m2"]))
}

fn stored(store: &MemoryStore) -> Vec<Memory> {
    store.list(&Filter::default()).unwrap()
}

fn by_content<'a>(all: &'a [Memory], content: &str) -> &'a Memory {
    all.iter().find(|m| m.content == content).unwrap_or_else(|| panic!("no memory `{content}` in {all:?}"))
}

/// A span of session `s1` over `prompts` of (decision id, turn, text).
fn span(prompts: &[(&str, u32, &str)], facts: &[&str], diff: &[&str]) -> ScribeSpan {
    ScribeSpan {
        session: SessionId::from("s1"),
        turns: prompts.iter().map(|p| p.1).collect(),
        prompts: prompts
            .iter()
            .map(|p| SpanPrompt { decision_id: p.0.into(), turn: p.1, text: p.2.into() })
            .collect(),
        facts: strings(facts),
        diff: strings(diff),
        paths: Vec::new(),
        last_decision: prompts.last().map(|p| p.0.to_string()),
    }
}

fn commit(db: &Db, sha: &str, session: &str, subject: &str, paths: &[&str], at: i64) {
    let (sha, session, subject) = (sha.to_string(), session.to_string(), subject.to_string());
    let paths = serde_json::to_string(paths).unwrap();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO commits (sha, session_id, turn, paths, subject, made_by_teff, at) VALUES (?1, ?2, 3, ?3, ?4, 1, ?5)",
            (sha, session, paths, subject, at),
        )?;
        Ok(())
    })
    .unwrap();
}

fn tool_fact(facts: &Facts, turn: u32, tool: &str, paths: &[&str], exit: i32) {
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some(tool.into());
    fact.paths = strings(paths);
    fact.exit_code = Some(exit);
    facts.record(&SessionId::from("s1"), turn, fact);
}

/// A masking redactor for the one token the tests plant.
struct Mask;

impl Redactor for Mask {
    fn redact(&self, text: &str) -> String {
        text.replace("sk-live-4242", "[redacted]")
    }
}

#[test]
fn parse_reply_accepts_a_valid_reply_and_an_empty_one() {
    let rows = parse(json!([
        one_row("decision", "Use argon2 for password hashing", json!("the audit required a memory-hard hash"), json!(null)),
        one_row("fact", "The login route lives in src/auth/login.rs", json!(null), json!("m1")),
    ]))
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ScribeRow {
                kind: MemoryType::Decision,
                content: "Use argon2 for password hashing".into(),
                why: Some("the audit required a memory-hard hash".into()),
                supersedes: None,
            },
            ScribeRow {
                kind: MemoryType::Fact,
                content: "The login route lives in src/auth/login.rs".into(),
                why: None,
                supersedes: Some("m1".into()),
            },
        ]
    );
    assert!(parse(json!([])).unwrap().is_empty());
}

#[test]
fn parse_reply_names_the_first_broken_rule() {
    let good = || one_row("fact", "A valid row", json!(null), json!(null));
    let broken = |row: serde_json::Value| parse(json!([good(), row])).unwrap_err();
    assert_eq!(broken(one_row("fact", "   ", json!(null), json!(null))), "row 2: content is empty");
    assert_eq!(
        broken(one_row("fact", &"x".repeat(201), json!(null), json!(null))),
        "row 2: content has 201 characters; the limit is 200"
    );
    assert_eq!(
        broken(one_row("decision", "Chose argon2", json!(null), json!(null))),
        "row 2: why is required for a decision"
    );
    assert_eq!(
        broken(one_row("decision", "Chose argon2", json!("  "), json!(null))),
        "row 2: why is required for a decision"
    );
    let unknown_type = broken(one_row("opinion", "Chose argon2", json!(null), json!(null)));
    assert!(unknown_type.starts_with("row 2: type opinion is not one of "), "{unknown_type}");
    for allowed in ["fact", "convention", "preference", "decision", "user", "reference"] {
        assert!(unknown_type.contains(allowed), "{unknown_type} lists {allowed}");
    }
    assert_eq!(
        broken(one_row("fact", "Chose argon2", json!(null), json!("zzz"))),
        "row 2: supersedes zzz is not in the recent list"
    );
    let many: Vec<serde_json::Value> = (0..21).map(|i| one_row("fact", &format!("fact number {i}"), json!(null), json!(null))).collect();
    assert_eq!(parse(json!(many)).unwrap_err(), "more than 20 rows");
    let twenty: Vec<serde_json::Value> = (0..20).map(|i| one_row("fact", &format!("fact number {i}"), json!(null), json!(null))).collect();
    assert_eq!(parse(json!(twenty)).unwrap().len(), 20);
}

#[test]
fn repeated_content_in_one_reply_is_dropped() {
    let rows = parse(json!([
        one_row("fact", "Use argon2 for hashing", json!(null), json!(null)),
        one_row("fact", "  use ARGON2   for hashing ", json!(null), json!(null)),
        one_row("fact", "Tokens expire after an hour", json!(null), json!(null)),
    ]))
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].content, "Use argon2 for hashing", "the first of the repeats stays");
    assert_eq!(rows[1].content, "Tokens expire after an hour");
}

#[test]
fn load_span_reads_prompts_after_the_mark() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    for (i, id) in ["d1", "d2", "d3", "d4"].iter().enumerate() {
        let n = i as u32 + 1;
        decision(&db, id, "s1", n, &format!("prompt number {n}"), &[], 1000 * i64::from(n));
    }
    let facts = Facts::new(db.clone());
    tool_fact(&facts, 1, "edit", &["old/y.rs"], 0);
    tool_fact(&facts, 2, "edit", &["old/w.rs"], 0);
    tool_fact(&facts, 3, "edit", &["src/b.rs"], 0);
    let mut hook = Fact::new(FactKind::Hook);
    hook.tool = Some("memory".into());
    facts.record(&SessionId::from("s1"), 3, hook);
    tool_fact(&facts, 4, "test", &["src/a.rs"], 1);
    commit(&db, "9999999900000000", "s1", "chore: before the span", &["old/z.rs"], 1500);
    commit(&db, "abcdef0123456789", "s1", "fix: login", &["docs/x.md", "src/a.rs"], 3500);
    commit(&db, "12345678abcdef00", "s1", "docs: notes", &["docs/x.md", "docs/y.md", "src/b.rs"], 4500);
    db.flush().unwrap();
    let mark = RunMark { through_decision: Some("d2".into()), through_summary_at: None };
    let got = scribe::load_span(&db, &SessionId::from("s1"), &mark).unwrap();
    assert_eq!(got.session, SessionId::from("s1"));
    assert_eq!(got.turns, [3, 4]);
    assert_eq!(
        got.prompts,
        vec![
            SpanPrompt { decision_id: "d3".into(), turn: 3, text: "prompt number 3".into() },
            SpanPrompt { decision_id: "d4".into(), turn: 4, text: "prompt number 4".into() },
        ]
    );
    assert_eq!(got.last_decision.as_deref(), Some("d4"));
    assert_eq!(got.facts, ["3 edit src/b.rs exit 0", "4 test src/a.rs exit 1"]);
    let mut diff = got.diff.clone();
    diff.sort();
    assert_eq!(diff, ["12345678 docs: notes (3 files)", "abcdef01 fix: login (2 files)"]);
    assert_eq!(got.paths, ["docs/x.md", "docs/y.md", "src/a.rs", "src/b.rs"]);
    let all = scribe::load_span(&db, &SessionId::from("s1"), &RunMark::default()).unwrap();
    assert_eq!(all.prompts.len(), 4, "no mark reads every prompt");
}

#[test]
fn load_span_caps_prompts_at_thirty() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    for i in 1..=40u32 {
        decision(&db, &format!("d{i:02}"), "s1", i, &format!("prompt number {i}"), &[], 1000 + i64::from(i));
    }
    let got = scribe::load_span(&db, &SessionId::from("s1"), &RunMark::default()).unwrap();
    assert_eq!(got.prompts.len(), 30);
    assert_eq!(got.turns.len(), 30);
    assert_eq!(got.prompts[0].decision_id, "d01");
    assert_eq!(got.last_decision.as_deref(), Some("d30"));
}

#[tokio::test]
async fn empty_span_makes_no_model_call() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let (script, models) = models(&[]);
    let empty = span(&[], &[], &[]);
    let report = scribe::run_scribe(&models, &store, &empty, &strings(&["AUTH"]), None).await.unwrap();
    assert_eq!(report, ScribeReport::default());
    assert_eq!(script.requests().len(), 0);
    assert!(stored(&store).is_empty());
}

#[tokio::test]
async fn one_call_stores_rows_with_why_sources_tags_and_trust() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let text = reply(json!([
        one_row("decision", "Use argon2 for password hashing", json!("the audit required a memory-hard hash"), json!(null)),
        one_row("fact", "The login route lives in src/auth/login.rs", json!(null), json!(null)),
    ]));
    let (script, models) = models(&[text.as_str()]);
    let prompts = [
        ("d3", 3, "we use argon2 instead of bcrypt because the audit required a memory-hard hash"),
        ("d4", 4, "the login route is in src/auth/login.rs"),
    ];
    let s = span(&prompts, &["3 edit src/auth/login.rs exit 0"], &["abcdef01 fix: login (1 files)"]);
    let report = scribe::run_scribe(&models, &store, &s, &strings(&["AUTH"]), None).await.unwrap();
    assert_eq!((report.created, report.duplicates, report.rejected), (2, 0, 0));
    let all = stored(&store);
    assert_eq!(all.len(), 2);
    let decision = by_content(&all, "Use argon2 for password hashing");
    assert_eq!(decision.kind, MemoryType::Decision);
    assert_eq!(decision.why.as_deref(), Some("the audit required a memory-hard hash"));
    assert_eq!(decision.trust, Trust::Model);
    assert_eq!(decision.sot_tags, ["AUTH"]);
    assert!(decision.compiled_at.is_some());
    for source in ["turn:s1:3", "turn:s1:4", "dec:d3", "dec:d4"] {
        assert!(decision.sources.iter().any(|s| s == source), "{source} in {:?}", decision.sources);
    }
    let fact = by_content(&all, "The login route lives in src/auth/login.rs");
    assert_eq!(fact.kind, MemoryType::Fact);
    assert_eq!(fact.why, None);
    assert_eq!(fact.trust, Trust::Model);
    assert_eq!(fact.sot_tags, ["AUTH"]);
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "exactly one call");
    assert_eq!(requests[0].max_output, Some(1500));
    let user = requests[0].messages[0]
        .parts
        .iter()
        .find_map(|p| match p {
            teff_provider::Part::Text(t) => Some(t.clone()),
            _ => None,
        })
        .unwrap();
    assert!(user.contains("because the audit required a memory-hard hash"), "the prompt text is sent");
    assert!(user.contains("3 edit src/auth/login.rs exit 0"), "the fact lines are sent");
    assert!(user.contains("abcdef01 fix: login"), "the diff lines are sent");
    assert!(user.contains("recent:"), "the recent list is sent");
}

#[tokio::test]
async fn duplicate_row_is_counted_not_stored() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    store.insert_unique(NewMemory::new("Use argon2 for hashing", MemoryType::Fact)).unwrap();
    assert_eq!(norm_sha("Use argon2 for hashing"), norm_sha("use ARGON2 for hashing"));
    let text = reply(json!([
        one_row("fact", "use ARGON2 for hashing", json!(null), json!(null)),
        one_row("fact", "Tokens expire after an hour", json!(null), json!(null)),
    ]));
    let (_script, models) = models(&[text.as_str()]);
    let s = span(&[("d3", 3, "we use argon2 for hashing and tokens expire after an hour")], &[], &[]);
    let report = scribe::run_scribe(&models, &store, &s, &[], None).await.unwrap();
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.created, 1);
    assert_eq!(stored(&store).len(), 2, "the duplicate is not a third row");
}

#[tokio::test]
async fn redactor_runs_before_the_write() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let text = reply(json!([one_row(
        "decision",
        "Rotate the key sk-live-4242 monthly",
        json!("the key sk-live-4242 leaked once"),
        json!(null)
    )]));
    let (_script, models) = models(&[text.as_str()]);
    let s = span(&[("d3", 3, "rotate the key every month because it leaked once")], &[], &[]);
    let report = scribe::run_scribe(&models, &store, &s, &[], Some(&Mask as &dyn Redactor)).await.unwrap();
    assert_eq!(report.created, 1);
    let all = stored(&store);
    assert_eq!(all[0].content, "Rotate the key [redacted] monthly");
    assert_eq!(all[0].why.as_deref(), Some("the key [redacted] leaked once"));
    assert!(!all[0].content.contains("sk-live-4242"));
}

#[tokio::test]
async fn unsupported_why_is_stored_unverified() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let text = reply(json!([
        one_row("decision", "Cache moved to redis", json!("the cache needs redis persistence"), json!(null)),
        one_row("decision", "Adopt tracing spans", json!("quarterly planning meeting outcome"), json!(null)),
    ]));
    let (_script, models) = models(&[text.as_str()]);
    let s = span(&[("d3", 3, "we moved the cache to redis")], &["3 edit src/cache.rs exit 0"], &[]);
    let report = scribe::run_scribe(&models, &store, &s, &[], None).await.unwrap();
    assert_eq!((report.created, report.unverified), (2, 1));
    let all = stored(&store);
    assert_eq!(by_content(&all, "Cache moved to redis").verify, VerifyState::Unchecked);
    assert_eq!(by_content(&all, "Adopt tracing spans").verify, VerifyState::Unverified);
}

#[tokio::test]
async fn invalid_reply_twice_stores_nothing() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db);
    let bad = reply(json!([one_row("fact", "", json!(null), json!(null))]));
    let (script, models) = models(&["this is not json", bad.as_str()]);
    let s = span(&[("d3", 3, "we use argon2")], &[], &[]);
    let err = scribe::run_scribe(&models, &store, &s, &[], None).await.unwrap_err();
    match err {
        ScribeError::Invalid(detail) => assert!(detail.contains("content is empty"), "{detail}"),
        other => panic!("not Invalid: {other:?}"),
    }
    assert_eq!(script.requests().len(), 2, "one retry and no more");
    assert!(stored(&store).is_empty());
}

#[tokio::test]
async fn no_model_is_reported() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(Arc::clone(&db));
    let s = span(&[("d3", 3, "we use argon2")], &[], &[]);
    let err = scribe::run_scribe(&NoModels, &store, &s, &[], None).await.unwrap_err();
    match err {
        ScribeError::NoModel(hint) => assert_eq!(hint, "set the utility role"),
        other => panic!("not NoModel: {other:?}"),
    }
    assert!(stored(&store).is_empty());
}
