use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use teff_core::config::{JudgeConfig, SourceBand};
use teff_core::gate::DecisionSink;
use teff_core::gate::store::{card_sha, question_sha};
use teff_core::judge_band::band_for_source;
use teff_core::judge_cache::{AnswerCache, DbAnswerCache, key_for, lookup};
use teff_core::judge_transport::Source;
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{AnswerMeta, Tier};
use teff_gate::labels::answer_from_probabilities;
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::Db;

const MODEL: &str = "typesafe/jev-1.14";

fn open() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    (dir, db)
}

fn card(text: &str) -> Card {
    Card { text: text.into() }
}

fn choice() -> Question {
    Question { kind: Kind::Choice, text: "which?".into(), options: vec!["a".into(), "b".into()] }
}

fn noul() -> Question {
    Question { kind: Kind::Noul, text: "in scope?".into(), options: vec![] }
}

fn answer() -> Answer {
    Answer { probabilities: vec![0.9, 0.1], decoded: Decoded::Choice(0), checkpoint: MODEL.into(), cached: false }
}

fn remote(provider: &str) -> AnswerMeta {
    AnswerMeta {
        tier: Tier::Remote,
        provider: Some(provider.into()),
        model: Some(MODEL.into()),
        context_sha: None,
        latency_ms: Some(12),
        cascade: None,
    }
}

/// Records a remote Jev answer through the sink and waits for the write.
fn record(db: &Arc<Db>, card: &Card, q: &Question) {
    let sink = DecisionSink::new(db.clone());
    sink.record_judged(Use::Scope, card, q, &answer(), &remote("openrouter"));
    db.flush().unwrap();
}

/// One stored row, written straight into the table.
struct Put<'a> {
    card: &'a str,
    q: &'a Question,
    judge: &'a str,
    cached: i64,
    probabilities: &'a str,
}

fn put(db: &Db, row: &Put<'_>) {
    static N: AtomicU64 = AtomicU64::new(0);
    let id = format!("row-{}", N.fetch_add(1, Ordering::Relaxed));
    let card_hash = card_sha(row.card);
    let card = row.card.to_string();
    let question = row.q.text.clone();
    let kind = row.q.kind.type_name().to_string();
    let options = serde_json::to_string(&row.q.options).unwrap();
    let probabilities = row.probabilities.to_string();
    let judge = row.judge.to_string();
    let cached = row.cached;
    let question_hash = question_sha(row.q);
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO judge_answers (id, session_id, use_no, card_sha, card, question, kind, options,
            probabilities, decoded, checkpoint, cached, created_at, judge, judge_model, source, question_sha)
            VALUES (?1, NULL, 1, ?2, ?3, ?4, ?5, ?6, ?7, '\"unknown\"', 'm', ?8, 1, ?9, ?10, 'jev', ?11)",
            rusqlite::params![id, card_hash, card, question, kind, options, probabilities, cached, judge, MODEL, question_hash],
        )?;
        Ok(())
    })
    .unwrap();
}

fn remote_row<'a>(card: &'a str, q: &'a Question, probabilities: &'a str) -> Put<'a> {
    Put { card, q, judge: "remote", cached: 0, probabilities }
}

fn jev(card_text: &str, q: &Question) -> teff_core::judge_cache::CacheKey {
    key_for(Source::Jev, MODEL, &card(card_text), q)
}

#[test]
fn a_recorded_remote_answer_is_a_hit_for_the_same_key() {
    let (_dir, db) = open();
    let c = card("jev card");
    let q = choice();
    record(&db, &c, &q);
    let key = key_for(Source::Jev, MODEL, &c, &q);
    assert_eq!((key.model.as_str(), key.card_sha.as_str()), (MODEL, card_sha(&c.text).as_str()));
    assert_eq!(key.question_sha, question_sha(&q));
    let cache = DbAnswerCache::new(db.clone());
    assert_eq!(cache.get(&key), Some(vec![0.9, 0.1]));
}

#[test]
fn any_key_part_changed_is_a_miss() {
    let (_dir, db) = open();
    let q = choice();
    record(&db, &card("jev card"), &q);
    let cache = DbAnswerCache::new(db.clone());
    let base = jev("jev card", &q);
    assert!(cache.get(&base).is_some(), "the unchanged key is a hit");

    let mut other_source = base.clone();
    other_source.source = Source::Google;
    let mut other_model = base.clone();
    other_model.model = "another/model".into();
    let other_text = jev("jev card", &Question { text: "which one?".into(), ..q.clone() });
    let other_option = jev("jev card", &Question { options: vec!["a".into(), "c".into()], ..q.clone() });
    let other_card = jev("another card", &q);
    for (what, key) in [
        ("source", other_source),
        ("model", other_model),
        ("question text", other_text),
        ("one option", other_option),
        ("card text", other_card),
    ] {
        assert_eq!(cache.get(&key), None, "a changed {what} must miss");
    }
}

#[test]
fn cache_hit_rows_and_rule_rows_are_never_hits() {
    let (_dir, db) = open();
    let q = noul();
    put(&db, &remote_row("control", &q, "[0.5]"));
    put(&db, &Put { cached: 1, ..remote_row("a cache hit", &q, "[0.5]") });
    put(&db, &Put { judge: "fallback", ..remote_row("a rule answer", &q, "[0.5]") });
    let cache = DbAnswerCache::new(db.clone());
    assert_eq!(cache.get(&jev("control", &q)), Some(vec![0.5]));
    assert_eq!(cache.get(&jev("a cache hit", &q)), None);
    assert_eq!(cache.get(&jev("a rule answer", &q)), None);
}

#[test]
fn bad_probabilities_are_a_miss() {
    let (_dir, db) = open();
    let q = noul();
    for (card_text, stored) in [("good", "[0.5]"), ("empty", "[]"), ("nan", "[NaN]"), ("negative", "[-0.1]")] {
        put(&db, &remote_row(card_text, &q, stored));
    }
    let cache = DbAnswerCache::new(db.clone());
    assert_eq!(cache.get(&jev("good", &q)), Some(vec![0.5]));
    for card_text in ["empty", "nan", "negative"] {
        assert_eq!(cache.get(&jev(card_text, &q)), None, "{card_text}");
    }
}

#[test]
fn lookup_returns_per_question_hits() {
    let (_dir, db) = open();
    let (a, b) = (choice(), noul());
    put(&db, &remote_row("whole", &a, "[0.9,0.1]"));
    put(&db, &remote_row("whole", &b, "[0.5]"));
    put(&db, &remote_row("half", &a, "[0.9,0.1]"));
    let cache = DbAnswerCache::new(db.clone());
    let items = [(card("whole"), vec![a.clone(), b.clone()]), (card("half"), vec![a, b])];
    let hits = lookup(&cache, Source::Jev, MODEL, &items);
    assert_eq!(hits, vec![vec![Some(vec![0.9, 0.1]), Some(vec![0.5])], vec![Some(vec![0.9, 0.1]), None]]);
}

#[test]
fn cached_answer_decodes_with_the_current_band() {
    let (_dir, db) = open();
    let q = noul();
    put(&db, &remote_row("band card", &q, "[0.5]"));
    let stored = DbAnswerCache::new(db.clone()).get(&jev("band card", &q)).expect("the row is a hit");
    let decode = |cfg: &JudgeConfig| {
        let (band, _) = band_for_source(cfg, Source::Jev);
        answer_from_probabilities(&q, stored.clone(), band, MODEL).decoded
    };
    assert_eq!(decode(&JudgeConfig::default()), Decoded::Unknown);
    let narrow = SourceBand { unsure_low: Some(0.20), unsure_high: Some(0.40) };
    let cfg = JudgeConfig { jev: Some(narrow), ..JudgeConfig::default() };
    assert_eq!(decode(&cfg), Decoded::Noul(true));
}

#[test]
fn band_for_source_uses_source_then_start_then_default() {
    let band = |low: f64, high: f64| (low as f32, high as f32);
    let both = SourceBand { unsure_low: Some(0.2), unsure_high: Some(0.4) };
    let cfg = JudgeConfig { google: Some(both), ..JudgeConfig::default() };
    assert_eq!(band_for_source(&cfg, Source::Google), (band(0.2, 0.4), false));
    assert_eq!(band_for_source(&cfg, Source::Jev), (band(0.30, 0.90), false), "the other source keeps the starting band");

    let one = SourceBand { unsure_low: Some(0.1), unsure_high: None };
    let cfg = JudgeConfig { google: Some(one), unsure_low: 0.25, unsure_high: 0.85, ..JudgeConfig::default() };
    assert_eq!(band_for_source(&cfg, Source::Google), (band(0.25, 0.85), false), "one bound set means the starting band");

    let cfg = JudgeConfig { unsure_low: 0.9, unsure_high: 0.1, ..JudgeConfig::default() };
    assert_eq!(band_for_source(&cfg, Source::Jev), (band(0.30, 0.90), true), "an invalid starting band gives the default");
}

#[test]
fn no_sql_error_escapes() {
    let (_dir, db) = open();
    let q = choice();
    record(&db, &card("jev card"), &q);
    let cache = DbAnswerCache::new(db.clone());
    let key = jev("jev card", &q);
    assert!(cache.get(&key).is_some(), "the row is a hit before the table goes");
    db.write(|tx| {
        tx.execute("DROP TABLE judge_answers", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(cache.get(&key), None);
}
