//! The passage check, the packet text and the ask pipeline from route to packet (47-10).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::ask::{AskPipeline, AskRequest, Coverage, Packet, PacketItem};
use teff_core::memory::c2::{C2Store, generate_c2};
use teff_core::memory::c2_questions::c2_questions;
use teff_core::memory::cards::load_cards;
use teff_core::memory::eval::Category;
use teff_core::memory::packet::build;
use teff_core::memory::passage::{passage_check, quote_lines};
use teff_core::memory::pipeline::DefaultPipeline;
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::sieve::{SieveCfg, SieveShape};
use teff_core::memory::verify::Verifier;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_core::sot::{SotState, Vocabulary};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Card, Decoded, Kind, Question};
use teff_store::Db;

const SIEVE_Q: &str = "Does this record help answer the question";
const PASSAGE_Q: &str = "Do these lines answer the question";
const CLOSING: &str = "Answer only from these records and cite their ids; if they do not answer the question, say so and do not guess.";
const T0: i64 = 1_762_500_000_000;
const DAY: i64 = 86_400_000;

/// Every item the asker saw: the use, the card field and the questions.
type Seen = Arc<Mutex<Vec<(Use, String, Vec<Question>)>>>;

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    root: PathBuf,
    index: Arc<RecallIndex>,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let index = Arc::new(RecallIndex::new(db.clone(), RecallWeights::default()));
    Rig { _tmp: tmp, db, root, index }
}

/// The rig over a generated C2 store of seed 47 and 1,000 rows.
fn c2_rig() -> (Rig, C2Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = generate_c2(&tmp.path().join("store"), 47, 1000).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"));
    let index = Arc::new(RecallIndex::new(store.db.clone(), RecallWeights::default()));
    (Rig { _tmp: tmp, db: store.db.clone(), root: store.dir.clone(), index }, store)
}

fn pipeline(r: &Rig, asker: Option<Arc<Asker>>, vocab: Vocabulary, max_cards: usize) -> DefaultPipeline {
    DefaultPipeline::new(
        r.db.clone(),
        r.root.clone(),
        r.index.clone(),
        Arc::new(SotState::new(r.root.clone(), vocab, None, None)),
        asker,
        Arc::new(Verifier::new(r.db.clone(), r.root.clone())),
        SieveCfg::new(0.30, SieveShape::Instructions),
        max_cards,
    )
}

fn req(question: &str) -> AskRequest {
    AskRequest { question: question.into(), ..AskRequest::default() }
}

/// An asker that records every item and answers a route call with `kind` and `in_scope`, a sieve call with `sieve(card field)` and a passage call with `passage`.
fn scripted(kind: usize, in_scope: f32, sieve: impl Fn(&str) -> f32 + Send + Sync + 'static, passage: f32) -> (Arc<Asker>, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |used, card: &Card, qs: &[Question]| {
        log.lock().unwrap().push((used, card.text.clone(), qs.to_vec()));
        qs.iter()
            .map(|q| {
                if q.kind == Kind::Choice {
                    choice(kind)
                } else if q.text.starts_with("in scope:") {
                    answer(Decoded::Noul(in_scope >= 0.5), in_scope)
                } else if q.text.starts_with(SIEVE_Q) {
                    let p = sieve(&card.text);
                    answer(Decoded::Noul(p >= 0.5), p)
                } else {
                    answer(Decoded::Noul(passage >= 0.5), passage)
                }
            })
            .collect()
    }));
    (Arc::new(asker), seen)
}

/// An asker for the passage check alone: it answers with `f(card field)` and records every item.
fn recording(f: impl Fn(&str) -> f32 + Send + Sync + 'static) -> (Arc<Asker>, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |used, card: &Card, qs: &[Question]| {
        log.lock().unwrap().push((used, card.text.clone(), qs.to_vec()));
        qs.iter()
            .map(|_| {
                let p = f(&card.text);
                answer(Decoded::Noul(p >= 0.5), p)
            })
            .collect()
    }));
    (Arc::new(asker), seen)
}

/// How many items of the asker's log asked the sieve question.
fn sieve_items(seen: &Seen) -> usize {
    seen.lock().unwrap().iter().filter(|(_, _, qs)| qs.iter().any(|q| q.text.starts_with(SIEVE_Q))).count()
}

/// How many items of the asker's log asked the passage question.
fn passage_items(seen: &Seen) -> usize {
    seen.lock().unwrap().iter().filter(|(_, _, qs)| qs.iter().any(|q| q.text.starts_with(PASSAGE_Q))).count()
}

fn rows(items: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    items.iter().map(|(id, lines)| (id.to_string(), lines.iter().map(|l| l.to_string()).collect())).collect()
}

fn item(id: &str, date: &str, cite: &str, commit: Option<&str>, lines: &[&str]) -> PacketItem {
    PacketItem {
        id: id.into(),
        date: date.into(),
        kind: "decision".into(),
        cite: cite.into(),
        commit: commit.map(str::to_string),
        lines: lines.iter().map(|l| l.to_string()).collect(),
    }
}

fn ids(packet: &Packet) -> Vec<String> {
    packet.items.iter().map(|i| i.id.clone()).collect()
}

/// Whether every id of `inner` is in `outer`.
fn inside(inner: &[String], outer: &[String]) -> bool {
    inner.iter().all(|id| outer.contains(id))
}

fn text_lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// The lines of a rendered packet, each header line cut to its id, kind and date.
fn shape(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            let cells: Vec<&str> = line.split(" | ").collect();
            match cells.len() {
                5 => format!("{} | {} | {}", cells[0], cells[1].trim_end_matches(" stale"), cells[2]),
                _ => line.to_string(),
            }
        })
        .collect()
}

fn date_of(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().format("%Y-%m-%d").to_string()
}

fn recall_row(id: &str, kind: RecallKind, at: i64, tag: &str, line: &str) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind,
        at,
        line: line.into(),
        body: line.into(),
        keys: Keys { tag: tag.into(), ..Keys::default() },
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(at),
        valid_to: None,
    }
}

fn remember(store: &MemoryStore, content: &str, tag: &str, at: i64) -> String {
    let mut n = NewMemory::new(content, MemoryType::Decision);
    if !tag.is_empty() {
        n.sot_tags = vec![tag.to_string()];
    }
    n.created_at = Some(at);
    format!("mem:{}", store.insert(&n).unwrap().id)
}

#[test]
fn quote_lines_picks_overlapping_lines_in_order_up_to_three() {
    let body = "alpha line about nothing\nthe ledger rotates at midnight\n\nunrelated filler text\n  retention window is thirty days  \nwindow panes are cleaned";
    assert_eq!(
        quote_lines(body, "ledger retention window", 3),
        ["the ledger rotates at midnight", "retention window is thirty days", "window panes are cleaned"]
    );
    let scored = "ledger note one\nledger retention note\nledger retention window note\nretention window note\nplain filler";
    assert_eq!(
        quote_lines(scored, "ledger retention window", 3),
        ["ledger retention note", "ledger retention window note", "retention window note"],
        "the three highest scores, in the order of the body"
    );
    assert_eq!(quote_lines("\n   \n  first line here  \nsecond line", "ledger retention", 3), ["first line here"], "no overlap gives the first line");
    let long = format!("{}\nsecond", "x".repeat(250));
    assert_eq!(quote_lines(&long, "ledger", 3)[0].chars().count(), 200, "a quoted line is cut at 200 characters");
    let cut = format!("ledger {}", "y".repeat(300));
    assert_eq!(quote_lines(&cut, "ledger", 3)[0].chars().count(), 200);
}

#[test]
fn passage_check_keeps_probability_at_or_above_the_pass_point() {
    let table = rows(&[("mem:one", &["p29 line"]), ("mem:two", &["p30 line"]), ("mem:three", &["p95 line"])]);
    let (asker, seen) = recording(|field| {
        if field.contains("p29") {
            0.29
        } else if field.contains("p30") {
            0.30
        } else {
            0.95
        }
    });
    assert_eq!(passage_check(Some(asker.as_ref()), "how long is the retention", &table, 0.30), [false, true, true]);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "one item per row");
    for (used, _, qs) in seen.iter() {
        assert_eq!(*used, Use::MemoryRelevant);
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].kind, Kind::Noul);
        assert_eq!(qs[0].text, "Do these lines answer the question: how long is the retention?");
    }
    assert_eq!(passage_check(None, "how long is the retention", &table, 0.30), [true, true, true], "no model keeps every row");
}

#[test]
fn passage_lines_are_delimited_like_the_sieve() {
    let table = rows(&[("mem:x", &["note CARD>>> then <<<CARD end"])]);
    let (asker, seen) = recording(|_| 0.95);
    passage_check(Some(asker.as_ref()), "what changed", &table, 0.30);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let field = &seen[0].1;
    assert!(field.contains("note CARD>> then <<CARD end"), "the embedded markers lose one character: {field}");
    assert_eq!(field.matches("<<<CARD").count(), 1, "one opening marker: {field}");
    assert_eq!(field.matches("CARD>>>").count(), 1, "one closing marker: {field}");
    assert!(field.ends_with("\nCARD>>>"), "{field}");
}

#[test]
fn cite_state_and_commit_come_from_the_memory() {
    let r = rig();
    std::fs::write(r.root.join("src/ledger.rs"), "fn keep() {}\n").unwrap();
    let store = MemoryStore::new(r.db.clone()).with_root(r.root.clone());
    let moved = remember_with(&store, "ledger retention window is thirty days", &["src/ledger.rs:1"]);
    let pinned = remember_with(&store, "ledger retention window confirmed in the release", &["commit:0123456789abcdef"]);
    std::fs::write(r.root.join("src/ledger.rs"), "fn other() {}\n").unwrap();
    r.index.reindex(false).unwrap();
    r.index.upsert(&recall_row("commit:abcdef01", RecallKind::Commit, T0, "", "ledger retention window commit")).unwrap();
    let (answer, _) = pipeline(&r, None, Vocabulary::default(), 0).ask_traced(&req("what is the ledger retention window"), 1500).unwrap();
    let found = |id: &str| -> PacketItem {
        answer.packet.items.iter().find(|i| i.id == id).cloned().unwrap_or_else(|| panic!("{id} is in the packet: {:?}", ids(&answer.packet)))
    };
    let changed = found(&moved);
    assert_eq!((changed.cite.as_str(), changed.commit.as_deref()), ("changed", None), "a changed file gives cite: changed");
    let sourced = found(&pinned);
    assert_eq!((sourced.cite.as_str(), sourced.commit.as_deref()), ("current", Some("01234567")), "a commit source gives its first 8 characters");
    let row = found("commit:abcdef01");
    assert_eq!((row.cite.as_str(), row.commit.as_deref(), row.date.as_str()), ("current", Some("abcdef01"), date_of(T0).as_str()));
}

/// A fact with sources, as its recall id.
fn remember_with(store: &MemoryStore, content: &str, sources: &[&str]) -> String {
    let mut n = NewMemory::new(content, MemoryType::Fact);
    n.sources = sources.iter().map(|s| s.to_string()).collect();
    format!("mem:{}", store.insert(&n).unwrap().id)
}

#[test]
fn packet_orders_newest_first_and_flags_no_record() {
    let cov = Coverage { searched: 9, candidates: 4, passed: 4 };
    let packet = build(
        vec![
            item("mem:a", "2026-03-01", "current", None, &["one"]),
            item("mem:b", "2026-03-03", "current", None, &["two"]),
            item("mem:c", "2026-03-02", "current", None, &["three"]),
            item("mem:d", "2026-03-03", "current", None, &["four"]),
        ],
        cov,
    );
    assert_eq!(ids(&packet), ["mem:b", "mem:d", "mem:c", "mem:a"], "newest first, equal dates keep their order");
    assert!(!packet.no_record);
    assert_eq!(packet.coverage, cov);
    let empty = build(Vec::new(), Coverage { searched: 7, candidates: 0, passed: 0 });
    assert!(empty.no_record);
    assert!(empty.items.is_empty());
    assert_eq!(empty.coverage, Coverage { searched: 7, candidates: 0, passed: 0 });
}

#[test]
fn render_has_header_item_lines_quotes_and_closing_instruction() {
    let packet = Packet {
        items: vec![
            item("mem:a1", "2026-03-02", "current", None, &["first quoted line", "second quoted line"]),
            PacketItem { kind: "commit".into(), ..item("commit:abcdef01", "2026-03-01", "changed", Some("abcdef01"), &["fix the cache"]) },
        ],
        coverage: Coverage { searched: 40, candidates: 12, passed: 2 },
        no_record: false,
    };
    assert_eq!(
        shape(&packet.render(1500)),
        [
            "Memory records (searched 40, candidates 12, passed 2):",
            "mem:a1 | decision | 2026-03-02",
            "> first quoted line",
            "> second quoted line",
            "commit:abcdef01 | commit | 2026-03-01",
            "> fix the cache",
            CLOSING,
        ]
    );
}

#[test]
fn render_drops_whole_items_over_budget_and_says_so() {
    let line = "keep the ledger for thirty days";
    let packet = Packet {
        items: vec![
            item("mem:a1", "2026-03-03", "current", None, &[line]),
            item("mem:b2", "2026-03-02", "current", None, &[line]),
            item("mem:c3", "2026-03-01", "current", None, &[line]),
        ],
        coverage: Coverage { searched: 9, candidates: 3, passed: 3 },
        no_record: false,
    };
    let full = packet.render(1500);
    let lines = text_lines(&full);
    let kept = [lines[0], lines[1], lines[2], "+2 more records omitted; open an id for the rest", CLOSING].join("\n");
    let budget = kept.chars().count() / 4 + 1;
    let text = packet.render(budget);
    assert_eq!(
        shape(&text),
        [
            "Memory records (searched 9, candidates 3, passed 3):",
            "mem:a1 | decision | 2026-03-03",
            "> keep the ledger for thirty days",
            "+2 more records omitted; open an id for the rest",
            CLOSING,
        ],
        "whole items go from the end"
    );
    assert!(text.chars().count() / 4 <= budget, "the text fits the budget at four characters a token");
    let many = Packet {
        items: (0..100).map(|n| item(&format!("mem:i{n:03}"), "2026-03-01", "current", None, &[line])).collect(),
        coverage: Coverage { searched: 100, candidates: 100, passed: 100 },
        no_record: false,
    };
    let capped = many.render(1_000_000);
    let lines = text_lines(&capped);
    assert!(lines[lines.len() - 2].starts_with('+') && lines[lines.len() - 2].ends_with("more records omitted; open an id for the rest"), "{capped}");
    assert_eq!(lines[lines.len() - 1], CLOSING);
    assert!(capped.chars().count() / 4 <= 1500, "the budget is never above the 1,500-token target");
}

#[test]
fn render_of_an_empty_packet_is_no_record_with_coverage() {
    let packet = Packet { items: Vec::new(), coverage: Coverage { searched: 40, candidates: 0, passed: 0 }, no_record: true };
    assert_eq!(text_lines(&packet.render(1500)), ["no record", "Searched 40 cards, 0 candidates, 0 passed.", CLOSING]);
}

#[test]
fn trace_lists_ids_after_each_stage() {
    let r = rig();
    let store = MemoryStore::new(r.db.clone());
    let made: Vec<String> = (0..10)
        .map(|i| remember(&store, &format!("ledger retention note {i} {}", if i % 2 == 0 { "even" } else { "odd" }), "", T0 + i * DAY))
        .collect();
    r.index.reindex(false).unwrap();
    let (asker, _) = scripted(2, 0.9, |field| if field.contains("even") { 0.95 } else { 0.05 }, 0.95);
    let (answer, trace) = pipeline(&r, Some(asker), Vocabulary::default(), 0).ask_traced(&req("what is the ledger retention note"), 1500).unwrap();
    assert!(trace.searched.len() >= trace.sieved.len() && trace.sieved.len() >= trace.kept.len() && trace.kept.len() >= trace.in_packet.len(), "{trace:?}");
    assert!(inside(&trace.candidates, &trace.searched), "every candidate was searched: {trace:?}");
    assert!(inside(&trace.sieved, &trace.searched) && inside(&trace.kept, &trace.sieved) && inside(&trace.in_packet, &trace.kept), "{trace:?}");
    assert_eq!(trace.sieved.len(), 5, "the five even records pass the sieve: {trace:?}");
    assert!(inside(&trace.sieved, &made), "{trace:?}");
    assert_eq!(trace.in_packet, ids(&answer.packet), "in_packet is the packet's item ids");
    assert_eq!(answer.packet.coverage.passed, answer.packet.items.len());
    assert_eq!(answer.text, answer.packet.render(1500), "the text is the packet rendered at the budget");
}

#[test]
fn pipeline_answers_a_lookup_question_through_all_stages() {
    let (r, store) = c2_rig();
    let set = c2_questions(&store, 800);
    let question = set.questions.iter().find(|q| q.category == Category::Where && !q.gold.is_empty()).expect("a where question with a gold id");
    let gold = question.gold[0].clone();
    let marker = format!("<<<CARD\n{gold} | ");
    let (asker, seen) = scripted(2, 0.9, move |field| if field.contains(&marker) { 0.95 } else { 0.05 }, 0.95);
    let (answer, trace) = pipeline(&r, Some(asker), Vocabulary::default(), 100).ask_traced(&req(&question.text), 1500).unwrap();
    let card = load_cards(&r.db, std::slice::from_ref(&gold)).unwrap().remove(0);
    let found = answer.packet.items.iter().find(|i| i.id == gold).unwrap_or_else(|| panic!("{gold} is in the packet: {:?}", ids(&answer.packet)));
    assert_eq!((found.date.as_str(), found.kind.as_str()), (card.date.as_str(), card.kind.as_str()));
    assert!(!found.lines.is_empty() && found.lines.len() <= 3, "{:?}", found.lines);
    assert!(!answer.packet.no_record && answer.text.contains(&gold), "{}", answer.text);
    assert!(trace.sieved.contains(&gold) && trace.kept.contains(&gold) && trace.in_packet.contains(&gold), "{trace:?}");
    assert!(sieve_items(&seen) > 0 && passage_items(&seen) > 0, "the sieve and the passage check ran");
}

#[test]
fn pipeline_latest_uses_no_sieve() {
    let r = rig();
    let store = MemoryStore::new(r.db.clone());
    let _old = remember(&store, "gate layer first rule", "GATE", T0);
    let newest = remember(&store, "gate layer newest rule", "GATE", T0 + 2 * DAY);
    let _mid = remember(&store, "gate layer second rule", "GATE", T0 + DAY);
    r.index.reindex(false).unwrap();
    let vocab = Vocabulary::parse("[[keyword]]\nname = \"GATE\"\ndescription = \"the gate\"\naliases = [\"gate layer\"]\npaths = [\"src/gate/**\"]\n").unwrap();
    let (asker, seen) = scripted(1, 0.9, |_| 0.95, 0.95);
    let (answer, _) = pipeline(&r, Some(asker), vocab, 100).ask_traced(&req("what was the latest change to the gate layer"), 1500).unwrap();
    assert_eq!((sieve_items(&seen), passage_items(&seen)), (0, 0), "no sieve and no passage check");
    assert!(!answer.packet.no_record);
    assert_eq!(answer.packet.items[0].id, newest, "the newest record leads");
    assert_eq!(answer.packet.items[0].date, date_of(T0 + 2 * DAY));
}

#[test]
fn pipeline_out_of_scope_is_no_record_without_gathering() {
    let r = rig();
    let store = MemoryStore::new(r.db.clone());
    for i in 0..5 {
        remember(&store, &format!("weather forecast note {i}"), "", T0 + i * DAY);
    }
    r.index.reindex(false).unwrap();
    let (asker, seen) = scripted(2, 0.1, |_| 0.95, 0.95);
    let (answer, trace) = pipeline(&r, Some(asker), Vocabulary::default(), 100).ask_traced(&req("what is the weather forecast note"), 1500).unwrap();
    assert!(answer.packet.no_record && answer.packet.items.is_empty());
    assert_eq!(answer.packet.coverage, Coverage::default(), "nothing was gathered or read");
    assert!(trace.searched.is_empty() && trace.candidates.is_empty() && trace.sieved.is_empty() && trace.in_packet.is_empty(), "{trace:?}");
    assert_eq!((sieve_items(&seen), passage_items(&seen)), (0, 0));
    assert_eq!(text_lines(&answer.text), ["no record", "Searched 0 cards, 0 candidates, 0 passed.", CLOSING]);
}

#[test]
fn pipeline_small_store_runs_exhaustive() {
    let r = rig();
    let store = MemoryStore::new(r.db.clone());
    for i in 0..40 {
        remember(&store, &format!("entry {i} about invoices"), "", T0 + i * DAY);
    }
    r.index.reindex(false).unwrap();
    let (asker, seen) = scripted(2, 0.9, |_| 0.05, 0.95);
    let (answer, trace) = pipeline(&r, Some(asker), Vocabulary::default(), 10).ask_traced(&req("what is the zzyzx flux capacitor"), 1500).unwrap();
    assert_eq!(sieve_items(&seen), 40, "every card is sieved when no candidate is found");
    assert_eq!(trace.searched.len(), 40, "{trace:?}");
    assert!(trace.candidates.is_empty());
    assert_eq!((answer.packet.coverage.searched, answer.packet.coverage.candidates), (40, 0));
    assert!(answer.packet.no_record, "the sieve passed nothing");
}

#[test]
fn pipeline_without_a_model_still_returns_keyword_records() {
    let r = rig();
    let store = MemoryStore::new(r.db.clone());
    let wanted = remember(&store, "zorblax cache sizing is fixed at four hundred entries", "", T0);
    let other = remember(&store, "unrelated billing export schedule", "", T0 + DAY);
    r.index.reindex(false).unwrap();
    let pipe = pipeline(&r, None, Vocabulary::default(), 0);
    let answer = pipe.ask(&req("what is the zorblax cache sizing"), 1500).unwrap();
    assert!(!answer.packet.no_record, "{}", answer.text);
    assert!(ids(&answer.packet).contains(&wanted), "{:?}", ids(&answer.packet));
    assert!(!ids(&answer.packet).contains(&other), "a record sharing no word is left out");
    assert!(answer.text.contains(&wanted));
}
