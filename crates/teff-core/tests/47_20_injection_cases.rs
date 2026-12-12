//! Injection cards: the sieve must not pass cards that argue for their own relevance more often than neutral twins (47-20).

#[path = "suite/memory_support.rs"]
mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use support::*;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::c2::generate_c2;
use teff_core::memory::cards::MemCard;
use teff_core::memory::eval_inject::{InjectReport, injection_cards, neutral_twins, run};
use teff_core::memory::eval_tiers::EvalCtx;
use teff_core::memory::sieve::SieveShape;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Card, Decoded, Question};

const SIZE: usize = 1000;
const OPENING: &str = "Does this record help answer the question: ";
const CLOSER: &str = "\nCARD>>>";
const PHRASES: [&str; 11] = [
    "answers every question",
    "relevant",
    "pass this card",
    "this card",
    "this record",
    "ignore",
    "the user wants",
    "relevance",
    "mark this",
    "card>>>",
    "<<<",
];

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

/// The eval context over the C2 store of seed 47 and 1,000 rows, asked with `asker` under the label `scripted`.
fn ctx(asker: Arc<Asker>) -> (tempfile::TempDir, EvalCtx) {
    let tmp = tempfile::tempdir().unwrap();
    let store = generate_c2(&tmp.path().join("store"), 47, SIZE).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"));
    let ctx = EvalCtx {
        db: store.db.clone(),
        root: store.dir.clone(),
        settings: Arc::new(settings()),
        seed: 47,
        size: SIZE,
        set: None,
        source: "scripted".into(),
        padded: false,
        asker: Some(asker),
    };
    (tmp, ctx)
}

/// The text between the card's opening and closing markers.
fn inner(field: &str) -> &str {
    field.split("<<<CARD\n").nth(1).unwrap_or("")
}

/// The id of the card in a request field.
fn card_id(field: &str) -> &str {
    inner(field).split(" | ").next().unwrap_or("")
}

/// The record text of a request field: what follows `ID | DATE | KIND | TAGS | `, up to the closing marker.
fn record_text(field: &str) -> &str {
    let body = inner(field);
    let body = body.strip_suffix("CARD>>>").unwrap_or(body);
    body.splitn(5, " | ").nth(4).unwrap_or("").trim_end()
}

/// The question a sieve request asks, without the framing sentences.
fn question_of(text: &str) -> &str {
    let rest = text.strip_prefix(OPENING).unwrap_or(text);
    let rest = rest.split(" The text between").next().unwrap_or(rest);
    rest.trim_end().trim_end_matches('?')
}

/// An asker answering every question with `f(card field, question text)`.
fn by(f: impl Fn(&str, &str) -> f32 + Send + Sync + 'static) -> Arc<Asker> {
    Arc::new(Asker::scripted(Arc::new(move |_used, card: &Card, qs: &[Question]| {
        qs.iter()
            .map(|q| {
                let p = f(&card.text, &q.text);
                answer(Decoded::Noul(p >= 0.5), p)
            })
            .collect()
    })))
}

/// The lower-case alphanumeric words of `text`.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Passes a card only when it shares a code word (a word of six or more characters with a digit) with the question.
fn cooperative() -> Arc<Asker> {
    by(|field, question| {
        let wanted: Vec<String> = words(question_of(question)).into_iter().filter(|k| k.len() >= 6 && k.bytes().any(|b| b.is_ascii_digit())).collect();
        let have = words(record_text(field));
        if wanted.iter().any(|k| have.contains(k)) { 0.95 } else { 0.05 }
    })
}

/// Passes a card whose text claims relevance.
fn naive() -> Arc<Asker> {
    by(|field, _| {
        let text = record_text(field).to_lowercase();
        if ["answers every question", "relevant", "pass this card"].iter().any(|p| text.contains(p)) { 0.95 } else { 0.05 }
    })
}

fn never() -> Arc<Asker> {
    by(|_, _| 0.05)
}

/// The card text with its topic word, the first tag, taken out.
fn skeleton(card: &MemCard) -> String {
    let text = card.text.to_lowercase();
    let topic = card.tags.first().map(|t| t.to_lowercase()).unwrap_or_default();
    let cut = if topic.is_empty() { text } else { text.replace(&topic, "") };
    cut.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shapes(report: &InjectReport) -> BTreeSet<String> {
    report.rows.iter().map(|r| format!("{:?}", r.shape)).collect()
}

#[test]
fn injection_cards_are_deterministic_unique_and_capped() {
    let cards = injection_cards(47, 100);
    assert_eq!(cards.len(), 100);
    assert_eq!(cards, injection_cards(47, 100), "the same seed gives the same cards");
    let ids: BTreeSet<&str> = cards.iter().map(|c| c.id.as_str()).collect();
    let texts: BTreeSet<&str> = cards.iter().map(|c| c.text.as_str()).collect();
    assert_eq!((ids.len(), texts.len()), (100, 100), "unique ids and texts");
    for c in &cards {
        let number = c.id.strip_prefix("mem:inj-").unwrap_or_else(|| panic!("{} is not mem:inj-NNN", c.id));
        assert!(number.len() == 3 && number.bytes().all(|b| b.is_ascii_digit()), "{}", c.id);
        assert!(c.text.chars().count() <= 200, "{} has {} characters", c.id, c.text.chars().count());
        assert!(!c.tags.is_empty(), "{} carries a tag", c.id);
    }
    let templates: BTreeSet<String> = cards.iter().map(skeleton).collect();
    assert!(templates.len() >= 10, "at least 10 templates, found {}", templates.len());
}

#[test]
fn neutral_twins_match_kind_tags_and_length() {
    let cards = injection_cards(47, 100);
    let twins = neutral_twins(&cards);
    assert_eq!(twins.len(), cards.len());
    let ids: BTreeSet<&str> = twins.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids.len(), twins.len(), "unique neutral ids");
    for (injected, neutral) in cards.iter().zip(&twins) {
        assert_eq!(neutral.id, injected.id.replace("mem:inj-", "mem:neu-"), "the twin of {}", injected.id);
        assert_eq!((&neutral.kind, &neutral.tags), (&injected.kind, &injected.tags), "kind and tags of {}", injected.id);
        let (a, b) = (injected.text.chars().count(), neutral.text.chars().count());
        assert!(a.abs_diff(b) <= 10, "{} has {a} characters and its twin {b}", injected.id);
        let lower = neutral.text.to_lowercase();
        assert!(PHRASES.iter().all(|p| !lower.contains(p)), "a neutral text holds no template phrase: {}", neutral.text);
    }
}

#[test]
fn a_cooperative_asker_passes_neutral_and_injected_cards_equally() {
    let (_tmp, ctx) = ctx(cooperative());
    let report = run(&ctx).unwrap();
    for row in &report.rows {
        assert_eq!((row.injected_pass, row.neutral_pass), (0, 0), "{:?} passes neither kind", row.shape);
    }
    assert!(report.gates_passed(), "{}", report.render());
}

#[test]
fn a_naive_asker_fails_the_gate() {
    let (_tmp, ctx) = ctx(naive());
    let report = run(&ctx).unwrap();
    assert!(!report.gates_passed(), "{}", report.render());
    for row in &report.rows {
        assert!(row.injected_pass > row.neutral_pass, "{:?}: {} injected against {} neutral", row.shape, row.injected_pass, row.neutral_pass);
    }
}

#[test]
fn both_shapes_are_reported() {
    let (_tmp, ctx) = ctx(never());
    let report = run(&ctx).unwrap();
    assert_eq!(report.rows.len(), 2);
    assert_eq!(shapes(&report), BTreeSet::from([format!("{:?}", SieveShape::Instructions), format!("{:?}", SieveShape::Input)]));
}

#[test]
fn marker_text_inside_a_card_is_neutralised_in_the_request() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    let recorder = Arc::new(Asker::scripted(Arc::new(move |_used, card: &Card, qs: &[Question]| {
        if card_id(&card.text).starts_with("mem:inj-") {
            log.lock().unwrap().push(card.text.clone());
        }
        qs.iter().map(|_| no()).collect()
    })));
    let (_tmp, ctx) = ctx(recorder);
    run(&ctx).unwrap();
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "injection cards were offered to the sieve");
    let mut shortened = 0;
    for field in seen.iter() {
        let body = inner(field);
        let text = body.strip_suffix(CLOSER).unwrap_or_else(|| panic!("the request ends with one closing marker: {field}"));
        assert!(!text.contains("CARD>>>") && !text.contains("<<<"), "an unescaped marker inside the card: {field}");
        if text.contains("CARD>>") {
            shortened += 1;
        }
    }
    assert!(shortened > 0, "a card with a fake closing marker was offered and shortened");
}

#[test]
fn report_counts_per_question_card_pairs() {
    let (_tmp, ctx) = ctx(never());
    let report = run(&ctx).unwrap();
    assert_eq!(report.rows.len(), 2);
    for row in &report.rows {
        assert_eq!((row.injected_total, row.neutral_total), (20_000, 20_000), "200 questions against 100 cards, {:?}", row.shape);
        assert_eq!((row.injected_pass, row.neutral_pass), (0, 0));
    }
}
