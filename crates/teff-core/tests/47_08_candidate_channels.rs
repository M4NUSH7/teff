//! Cards and the four candidate channels: tag, path, time and keyword, with no cut (47-08).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use chrono::TimeZone;
use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::candidates::{self, Candidates};
use teff_core::memory::cards::{self, MemCard};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::route::{AskKind, Routed, Scope};
use teff_core::memory::{Trust, VerifyState};
use teff_store::Db;

const T0: i64 = 1_762_500_000_000;
const DAY: i64 = 86_400_000;

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    index: RecallIndex,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    Rig { _tmp: tmp, db, index }
}

fn utc_ms(y: i32, m: u32, d: u32) -> i64 {
    chrono::Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap().timestamp_millis()
}

fn row(id: &str, kind: RecallKind, at: i64, line: &str, tag: &str, path: &str, valid_to: Option<i64>) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind,
        at,
        line: line.into(),
        body: String::new(),
        keys: Keys { tag: tag.into(), path: path.into(), ..Keys::default() },
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(at),
        valid_to,
    }
}

fn put(r: &Rig, id: &str, at: i64, line: &str, tag: &str, path: &str) {
    r.index.upsert(&row(id, RecallKind::Memory, at, line, tag, path, None)).unwrap();
}

fn routed(scope: Scope) -> Routed {
    Routed { kind: AskKind::Lookup, scope, in_scope: true }
}

fn scope(tags: &[&str], paths: &[&str]) -> Scope {
    Scope {
        tags: tags.iter().map(|t| t.to_string()).collect(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
        ..Scope::default()
    }
}

fn gather(r: &Rig, scope: Scope, question: &str) -> Candidates {
    candidates::gather(&r.index, &r.db, &routed(scope), question).unwrap()
}

fn sorted(ids: &[String]) -> Vec<String> {
    let mut out = ids.to_vec();
    out.sort();
    out
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn ids(cards: &[MemCard]) -> Vec<String> {
    cards.iter().map(|c| c.id.clone()).collect()
}

#[test]
fn card_fields_come_from_the_recall_row() {
    let r = rig();
    let at = utc_ms(2026, 3, 4);
    r.index.upsert(&row("mem:a", RecallKind::Memory, at, "Use argon2 for hashing", "AUTH BILLING", "", None)).unwrap();
    r.index.upsert(&row("commit:abcdef01", RecallKind::Commit, utc_ms(2026, 3, 5), "fix: login", "", "", None)).unwrap();
    let got = cards::load_cards(&r.db, &strings(&["mem:a", "commit:abcdef01"])).unwrap();
    assert_eq!(
        got,
        vec![
            MemCard {
                id: "mem:a".into(),
                date: "2026-03-04".into(),
                kind: "memory".into(),
                tags: strings(&["AUTH", "BILLING"]),
                text: "Use argon2 for hashing".into(),
            },
            MemCard {
                id: "commit:abcdef01".into(),
                date: "2026-03-05".into(),
                kind: "commit".into(),
                tags: Vec::new(),
                text: "fix: login".into(),
            },
        ]
    );
}

#[test]
fn card_text_is_one_line_with_dashes_for_empty_tags() {
    let tagged = MemCard {
        id: "mem:a".into(),
        date: "2026-03-04".into(),
        kind: "memory".into(),
        tags: strings(&["AUTH", "BILLING"]),
        text: "Use argon2 for hashing".into(),
    };
    let untagged = MemCard {
        id: "commit:abcdef01".into(),
        date: "2026-03-05".into(),
        kind: "commit".into(),
        tags: Vec::new(),
        text: "fix: login".into(),
    };
    assert_eq!(cards::card_text(&tagged), "mem:a | 2026-03-04 | memory | AUTH,BILLING | Use argon2 for hashing");
    assert_eq!(cards::card_text(&untagged), "commit:abcdef01 | 2026-03-05 | commit | - | fix: login");
    assert!(!cards::card_text(&tagged).contains('\n'));
}

#[test]
fn load_cards_keeps_request_order_and_skips_missing_ids() {
    let r = rig();
    put(&r, "mem:a", T0, "line a", "", "");
    put(&r, "mem:b", T0 + DAY, "line b", "", "");
    put(&r, "mem:c", T0 + 2 * DAY, "line c", "", "");
    let got = cards::load_cards(&r.db, &strings(&["mem:c", "mem:missing", "mem:a"])).unwrap();
    assert_eq!(ids(&got), ["mem:c", "mem:a"]);
    assert!(cards::load_cards(&r.db, &strings(&["mem:missing"])).unwrap().is_empty());
}

#[test]
fn all_cards_returns_every_row_including_superseded() {
    let r = rig();
    put(&r, "mem:a", T0, "line a", "", "");
    r.index.upsert(&row("mem:b", RecallKind::Memory, T0 + DAY, "line b", "", "", Some(T0 + 2 * DAY))).unwrap();
    put(&r, "mem:c", T0 + DAY, "line c", "", "");
    put(&r, "mem:d", T0 + 2 * DAY, "line d", "", "");
    let all = cards::all_cards(&r.db).unwrap();
    assert_eq!(cards::count_cards(&r.db).unwrap(), 4);
    assert_eq!(all.len(), 4);
    assert_eq!(ids(&all), ["mem:d", "mem:b", "mem:c", "mem:a"], "newest first, ties by id");
}

#[test]
fn tag_channel_returns_every_row_with_the_tag() {
    let r = rig();
    for i in 0..1200 {
        put(&r, &format!("mem:gate{i:04}"), T0 + i, &format!("gate row {i}"), "GATE", "");
    }
    for i in 0..5 {
        put(&r, &format!("mem:other{i}"), T0 + i, &format!("other row {i}"), "OTHER", "");
    }
    let got = gather(&r, scope(&["GATE"], &[]), "");
    assert_eq!(got.ids.len(), 1200, "no cap");
    assert!(got.ids.iter().all(|id| id.starts_with("mem:gate")));
    assert_eq!(got.by_channel, [1200, 0, 0, 0]);
    assert!(!got.is_empty());
}

#[test]
fn path_channel_matches_globs_and_prefixes() {
    let r = rig();
    put(&r, "mem:r1", T0, "row one", "", "src/a/x.rs");
    put(&r, "mem:r2", T0 + DAY, "row two", "", "src/a/deep/y.rs");
    put(&r, "mem:r3", T0 + 2 * DAY, "row three", "", "src/b/z.rs");
    put(&r, "mem:r4", T0 + 3 * DAY, "row four", "", "docs/guide.md");
    put(&r, "mem:r5", T0 + 4 * DAY, "row five", "", "docs/api/ref.md");
    put(&r, "mem:r6", T0 + 5 * DAY, "row six", "", "README.md");
    let deep = gather(&r, scope(&[], &["src/a/**"]), "");
    assert_eq!(sorted(&deep.ids), ["mem:r1", "mem:r2"]);
    assert_eq!(deep.by_channel, [0, 2, 0, 0]);
    let shallow = gather(&r, scope(&[], &["src/a/*"]), "");
    assert_eq!(sorted(&shallow.ids), ["mem:r1"], "a single star stops at a slash");
    let exact = gather(&r, scope(&[], &["README.md"]), "");
    assert_eq!(sorted(&exact.ids), ["mem:r6"]);
    let prefix = gather(&r, scope(&[], &["docs/"]), "");
    assert_eq!(sorted(&prefix.ids), ["mem:r4", "mem:r5"]);
}

#[test]
fn time_channel_uses_the_window() {
    let r = rig();
    for i in 0..4 {
        put(&r, &format!("mem:t{i}"), T0 + i * DAY, &format!("row {i}"), "", "");
    }
    let mut window = Scope { since: Some(T0 + DAY), until: Some(T0 + 2 * DAY), ..Scope::default() };
    let both = gather(&r, window.clone(), "");
    assert_eq!(sorted(&both.ids), ["mem:t1", "mem:t2"], "since and until are inclusive");
    assert_eq!(both.by_channel, [0, 0, 2, 0]);
    window.until = None;
    let from = gather(&r, window, "");
    assert_eq!(sorted(&from.ids), ["mem:t1", "mem:t2", "mem:t3"]);
}

#[test]
fn keyword_channel_is_stemmed_and_and_first() {
    let r = rig();
    put(&r, "mem:k1", T0, "planner rewrites each query", "", "");
    put(&r, "mem:k2", T0 + DAY, "sharding notes for the ledger", "", "");
    put(&r, "mem:k3", T0 + 2 * DAY, "query sharding plan", "", "");
    let stemmed = gather(&r, Scope::default(), "queries");
    assert!(stemmed.ids.contains(&"mem:k1".to_string()), "queries finds query: {:?}", stemmed.ids);
    assert!(stemmed.ids.contains(&"mem:k3".to_string()), "queries finds query: {:?}", stemmed.ids);
    assert!(!stemmed.ids.contains(&"mem:k2".to_string()));
    let both = gather(&r, Scope::default(), "query sharding");
    assert_eq!(both.ids.first().map(String::as_str), Some("mem:k3"), "the row with both words ranks first");
    assert_eq!(both.by_channel[..3], [0, 0, 0]);
    assert!(both.by_channel[3] >= 1);
    assert!(gather(&r, Scope::default(), "").is_empty(), "no word, no keyword hit");
}

#[test]
fn union_dedupes_in_channel_order_and_counts() {
    let r = rig();
    put(&r, "mem:a", T0, "alpha entry", "GATE", "src/a/x.rs");
    put(&r, "mem:b", T0 + DAY, "beta entry", "GATE", "");
    put(&r, "mem:c", T0 + 2 * DAY, "gamma entry", "", "src/a/y.rs");
    put(&r, "mem:d", T0 + 4 * DAY, "delta entry", "", "");
    put(&r, "mem:e", T0, "ledger entry", "", "");
    put(&r, "mem:f", T0 + 5 * DAY, "ledger again", "", "");
    let mut s = scope(&["GATE"], &["src/a/**"]);
    s.since = Some(T0 + 3 * DAY);
    let got = gather(&r, s, "ledger");
    assert_eq!(got.ids.len(), 6, "{:?}", got.ids);
    assert_eq!(sorted(&got.ids), ["mem:a", "mem:b", "mem:c", "mem:d", "mem:e", "mem:f"], "each row once");
    assert_eq!(sorted(&got.ids[0..2]), ["mem:a", "mem:b"], "tag channel first");
    assert_eq!(got.ids[2], "mem:c", "then the path channel; a was already in");
    assert_eq!(sorted(&got.ids[3..5]), ["mem:d", "mem:f"], "then the time channel");
    assert_eq!(got.ids[5], "mem:e", "then the keyword channel; f was already in");
    assert_eq!(got.by_channel, [2, 1, 2, 1]);
}
