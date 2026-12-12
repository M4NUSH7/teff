//! The backfill: design commits, decision records and handoff sections become imported decisions that cite their source (47-15).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::backfill::{BackfillOpts, BackfillReport, backfill};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::{Filter, Memory, MemoryStore, MemoryType, Trust, VerifyState};
use teff_store::Db;

const T0: i64 = 1_762_500_000_000;
const DAY: i64 = 86_400_000;

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    index: RecallIndex,
    store: MemoryStore,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let store = MemoryStore::new(db.clone()).with_root(tmp.path().to_path_buf());
    Rig { _tmp: tmp, db, index, store }
}

fn put(r: &Rig, id: &str, kind: RecallKind, at: i64, line: &str, body: &str) {
    let row = RecallRow {
        id: id.into(),
        kind,
        at,
        line: line.into(),
        body: body.into(),
        keys: Keys::default(),
        trust: Trust::Harness,
        verify: VerifyState::Unchecked,
        source_ref: id.into(),
        valid_from: Some(at),
        valid_to: None,
    };
    r.index.upsert(&row).unwrap();
}

fn commit(r: &Rig, sha8: &str, at: i64, subject: &str, body: &str) {
    put(r, &format!("commit:{sha8}"), RecallKind::Commit, at, subject, body);
}

fn run(r: &Rig, opts: &BackfillOpts) -> BackfillReport {
    backfill(&r.store, &r.db, opts).unwrap()
}

fn stored(r: &Rig) -> Vec<Memory> {
    r.store.list(&Filter::default()).unwrap()
}

fn contents(memories: &[Memory]) -> Vec<String> {
    let mut out: Vec<String> = memories.iter().map(|m| m.content.clone()).collect();
    out.sort();
    out
}

fn sorted(items: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = items.iter().map(|s| s.to_string()).collect();
    out.sort();
    out
}

fn by_content<'a>(all: &'a [Memory], content: &str) -> &'a Memory {
    all.iter().find(|m| m.content == content).unwrap_or_else(|| panic!("no memory `{content}` in {all:?}"))
}

#[test]
fn design_commit_rule_accepts_and_rejects() {
    let r = rig();
    let accepted = [
        "feat(auth): add argon2 password hashing",
        "refactor!: split the recall index per source",
        "perf: cache the keyword stems",
        "Add a sieve that reads every card",
        "Replace the local judge with a remote tier",
    ];
    let rejected = [
        "fix typo in the readme",
        "docs: update the settings table",
        "Merge branch 'main' into integ/47-W3",
        "feat: add x",
        "feature flags are noisy today",
    ];
    for (i, subject) in accepted.iter().chain(rejected.iter()).enumerate() {
        commit(&r, &format!("{i:08x}"), T0 + i as i64, subject, "");
    }
    let report = run(&r, &BackfillOpts::default());
    assert_eq!((report.read, report.written, report.skipped_not_design), (10, 5, 5), "{report:?}");
    assert_eq!((report.duplicates, report.skipped_no_source), (0, 0));
    assert_eq!(contents(&stored(&r)), sorted(&accepted), "the five accepted subjects are stored, the five rejected are not");
}

#[test]
fn design_commits_become_imported_decisions_with_a_commit_source() {
    let r = rig();
    let subject = "refactor(store): split the recall index per source";
    commit(
        &r,
        "1a2b3c4d",
        T0,
        subject,
        "Each source keeps its own table because reindexing one should not lock the rest. A second sentence follows.",
    );
    commit(&r, "5e6f7a8b", T0 + DAY, "feat(cli): add the memory backfill command", "");
    let report = run(&r, &BackfillOpts::default());
    assert_eq!(report.written, 2, "{report:?}");
    let all = stored(&r);
    let m = by_content(&all, subject);
    assert_eq!(m.kind, MemoryType::Decision);
    assert_eq!(m.trust, Trust::Imported);
    assert_eq!(m.verify, VerifyState::Unchecked);
    assert!(m.compiled_at.is_none(), "a backfilled row is not a compiled one");
    assert_eq!(m.sources, ["commit:1a2b3c4d"]);
    let why = m.why.as_deref().expect("the first sentence of the body is the reason");
    assert!(why.starts_with("Each source keeps its own table because reindexing one should not lock the rest"), "{why}");
    assert!(!why.contains("second sentence"), "{why}");
    let bare = by_content(&all, "feat(cli): add the memory backfill command");
    assert_eq!(bare.why, None, "a commit without a body has no reason");
    assert_eq!(bare.sources, ["commit:5e6f7a8b"]);
}

#[test]
fn adr_rows_become_imported_decisions_with_an_adr_source() {
    let r = rig();
    put(
        &r,
        "adr:0001",
        RecallKind::Decision,
        T0,
        "Use sqlite for the project store",
        "# 0001 Use sqlite for the project store\n\nStatus: accepted\n\n## Decision\n\nWe use sqlite with WAL because it needs no server.\n\n## Consequences\n\nBackups copy one file.\n",
    );
    put(
        &r,
        "adr:0002",
        RecallKind::Decision,
        T0 + DAY,
        "Keep memory in teff.db",
        "# 0002 Keep memory in teff.db\n\n## Context\n\nOne file per project is easy to move.\n",
    );
    let report = run(&r, &BackfillOpts::default());
    assert_eq!((report.read, report.written), (2, 2), "{report:?}");
    let all = stored(&r);
    let first = by_content(&all, "Use sqlite for the project store");
    assert_eq!((first.kind, first.trust, first.verify), (MemoryType::Decision, Trust::Imported, VerifyState::Unchecked));
    assert_eq!(first.sources, ["adr:0001"]);
    assert_eq!(first.why.as_deref(), Some("We use sqlite with WAL because it needs no server."), "the first line under the Decision heading");
    let second = by_content(&all, "Keep memory in teff.db");
    assert_eq!(second.sources, ["adr:0002"]);
    assert_eq!(second.why.as_deref(), Some("One file per project is easy to move."), "the first line under the Context heading");
}

#[test]
fn content_and_why_are_cut_at_200() {
    let r = rig();
    let subject = format!("feat: add {}", "x".repeat(290));
    let body = format!("{}.", "y".repeat(300));
    commit(&r, "0badf00d", T0, &subject, &body);
    let report = run(&r, &BackfillOpts::default());
    assert_eq!(report.written, 1, "{report:?}");
    let all = stored(&r);
    assert_eq!(all[0].content, subject.chars().take(200).collect::<String>());
    assert_eq!(all[0].why.as_deref(), Some("y".repeat(200).as_str()));
}

#[test]
fn handoff_sections_become_imported_decisions_with_a_path_source() {
    let r = rig();
    put(&r, "md:.memory/handoff/47-W3.md#decisions", RecallKind::Memory, T0, "Chose argon2 over bcrypt for hashing", "The audit asked for a memory-hard hash.");
    put(&r, "md:.memory/Handoff/notes.md#scribe", RecallKind::Memory, T0 + DAY, "The scribe runs once per boundary", "");
    put(&r, "md:docs/guide.md#intro", RecallKind::Memory, T0 + 2 * DAY, "How to install the tool", "");
    let report = run(&r, &BackfillOpts::default());
    assert_eq!(report.written, 2, "only the rows under a handoff path are imported: {report:?}");
    let all = stored(&r);
    assert_eq!(all.len(), 2);
    let first = by_content(&all, "Chose argon2 over bcrypt for hashing");
    assert_eq!((first.kind, first.trust, first.verify), (MemoryType::Decision, Trust::Imported, VerifyState::Unchecked));
    assert_eq!(first.sources, [".memory/handoff/47-W3.md"], "the source is the file, not the section");
    assert_eq!(first.why, None);
    let second = by_content(&all, "The scribe runs once per boundary");
    assert_eq!(second.sources, [".memory/Handoff/notes.md"], "the match on handoff ignores case");
}

#[test]
fn no_source_means_no_row() {
    let r = rig();
    commit(&r, "", T0, "feat: add the thing that has no hash", "");
    put(&r, "adr:", RecallKind::Decision, T0, "A decision with no number", "## Decision\n\nIt has no source.\n");
    let report = run(&r, &BackfillOpts::default());
    assert_eq!((report.written, report.skipped_no_source), (0, 2), "{report:?}");
    assert!(stored(&r).is_empty());
}

#[test]
fn dry_run_writes_nothing() {
    let r = rig();
    commit(&r, "aaaaaaaa", T0, "feat(auth): add argon2 password hashing", "");
    commit(&r, "bbbbbbbb", T0 + DAY, "Replace the local judge with a remote tier", "");
    commit(&r, "cccccccc", T0 + 2 * DAY, "fix typo in the readme", "");
    put(&r, "adr:0001", RecallKind::Decision, T0, "Use sqlite for the project store", "## Decision\n\nIt needs no server.\n");
    let dry = run(&r, &BackfillOpts { dry_run: true, limit: None });
    assert!(stored(&r).is_empty(), "a dry run stores nothing");
    let real = run(&r, &BackfillOpts::default());
    assert_eq!(dry, real, "the dry report counts what the real run did");
    assert_eq!((real.written, real.skipped_not_design), (3, 1), "{real:?}");
    assert_eq!(stored(&r).len(), 3);
}

#[test]
fn limit_stops_after_n_newest_first() {
    let r = rig();
    commit(&r, "00000001", T0, "feat: add the first design change", "");
    commit(&r, "00000002", T0 + DAY, "feat: add the second design change", "");
    commit(&r, "00000003", T0 + 2 * DAY, "feat: add the third design change", "");
    commit(&r, "00000004", T0 + 3 * DAY, "feat: add the fourth design change", "");
    let report = run(&r, &BackfillOpts { dry_run: false, limit: Some(2) });
    assert_eq!(report.written, 2, "{report:?}");
    assert_eq!(contents(&stored(&r)), sorted(&["feat: add the third design change", "feat: add the fourth design change"]));
}

#[test]
fn second_run_writes_nothing() {
    let r = rig();
    commit(&r, "aaaaaaaa", T0, "feat(auth): add argon2 password hashing", "Chosen because the audit asked for it.");
    commit(&r, "bbbbbbbb", T0 + DAY, "Replace the local judge with a remote tier", "");
    put(&r, "adr:0001", RecallKind::Decision, T0, "Use sqlite for the project store", "## Decision\n\nIt needs no server.\n");
    let first = run(&r, &BackfillOpts::default());
    assert_eq!(first.written, 3, "{first:?}");
    let second = run(&r, &BackfillOpts::default());
    assert_eq!((second.written, second.duplicates), (0, 3), "{second:?}");
    assert_eq!(stored(&r).len(), 3, "the same rows, no new ones");
}

#[test]
fn non_design_commits_are_counted_and_skipped() {
    let r = rig();
    commit(&r, "deadbeef", T0, "fix typo in the readme", "");
    let report = run(&r, &BackfillOpts::default());
    assert_eq!((report.read, report.written, report.skipped_not_design), (1, 0, 1), "{report:?}");
    assert!(stored(&r).is_empty());
}
