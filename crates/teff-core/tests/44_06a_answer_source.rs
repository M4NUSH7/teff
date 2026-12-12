use std::sync::Arc;

use sha2::{Digest, Sha256};
use teff_core::gate::DecisionSink;
use teff_core::gate::store::{RequestStatus, card_sha, question_sha, rate_limited_share, record_request};
use teff_core::judge_transport::Source;
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{AnswerMeta, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::{Db, now_ms};

const SEP: &str = "\u{1f}";
const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn open() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    (dir, db)
}

fn question() -> Question {
    Question { kind: Kind::Choice, text: "which?".into(), options: vec!["a".into(), "b".into()] }
}

fn answer() -> Answer {
    Answer { probabilities: vec![0.9, 0.1], decoded: Decoded::Choice(0), checkpoint: "model-x".into(), cached: false }
}

fn hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn expected_question_sha(q: &Question) -> String {
    hex(&format!("{}{SEP}{}{SEP}{}", q.kind.type_name(), q.text, q.options.join(SEP)))
}

fn remote(provider: &str) -> AnswerMeta {
    AnswerMeta {
        tier: Tier::Remote,
        provider: Some(provider.into()),
        model: Some("typesafe/jev-1.14".into()),
        context_sha: None,
        latency_ms: Some(12),
        cascade: None,
    }
}

/// `(card, judge, judge_model, source, question_sha)` of every row, ordered by card.
type Row = (String, String, Option<String>, Option<String>, Option<String>);

fn rows(db: &Db) -> Vec<Row> {
    db.flush().unwrap();
    db.read(|c| {
        let mut s = c.prepare("SELECT card, judge, judge_model, source, question_sha FROM judge_answers ORDER BY card")?;
        Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<Result<_, _>>()?)
    })
    .unwrap()
}

fn names(db: &Db, sql: &str) -> Vec<String> {
    db.read(|c| {
        let mut s = c.prepare(sql)?;
        Ok(s.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    })
    .unwrap()
}

#[test]
fn migration_adds_columns_index_and_table() {
    let (_dir, db) = open();
    let columns = names(&db, "SELECT name FROM pragma_table_info('judge_answers')");
    for column in ["source", "question_sha"] {
        assert!(columns.iter().any(|c| c == column), "judge_answers has no {column}: {columns:?}");
    }
    let indexes = names(&db, "SELECT name FROM sqlite_master WHERE type='index'");
    for index in ["judge_answers_cache", "judge_requests_at"] {
        assert!(indexes.iter().any(|i| i == index), "no index {index}: {indexes:?}");
    }
    let tables = names(&db, "SELECT name FROM sqlite_master WHERE type='table'");
    assert!(tables.iter().any(|t| t == "judge_requests"), "no judge_requests table: {tables:?}");
}

#[test]
fn old_rows_keep_null_source() {
    let (_dir, db) = open();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,
            probabilities,decoded,checkpoint,cached,created_at)
            VALUES ('old',NULL,3,'sha','card','q','noul','[]','[]','\"unknown\"','none',0,1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let (source, sha): (Option<String>, Option<String>) = db
        .read(|c| Ok(c.query_row("SELECT source, question_sha FROM judge_answers WHERE id='old'", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap();
    assert_eq!((source, sha), (None, None));
}

#[test]
fn remote_jev_answer_records_source_jev() {
    let (_dir, db) = open();
    let sink = DecisionSink::new(db.clone());
    sink.record_judged(Use::Scope, &Card { text: "jev card".into() }, &question(), &answer(), &remote("openrouter"));
    let rows = rows(&db);
    assert_eq!(rows.len(), 1);
    let (_, judge, model, source, sha) = &rows[0];
    assert_eq!((judge.as_str(), model.as_deref(), source.as_deref()), ("remote", Some("typesafe/jev-1.14"), Some("jev")));
    let sha = sha.as_deref().expect("question_sha is always set");
    assert_eq!(sha.len(), 64);
    assert!(sha.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{sha}");
    assert_eq!(sha, expected_question_sha(&question()));
}

#[test]
fn remote_google_answer_records_source_google() {
    let (_dir, db) = open();
    let sink = DecisionSink::new(db.clone());
    sink.record_judged(Use::Scope, &Card { text: "google card".into() }, &question(), &answer(), &remote("google"));
    let rows = rows(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].3.as_deref(), Some("google"));
    assert_eq!(rows[0].2.as_deref(), Some("typesafe/jev-1.14"));
    assert_eq!(rows[0].4.as_deref().map(str::len), Some(64));
}

#[test]
fn rule_fallback_and_scripted_rows_have_no_source() {
    let (_dir, db) = open();
    let sink = DecisionSink::new(db.clone());
    let none = Answer { checkpoint: "none".into(), ..answer() };
    sink.record(Use::Scope, &Card { text: "a fallback".into() }, &question(), &none);
    sink.record_judged(Use::Scope, &Card { text: "b scripted".into() }, &question(), &answer(), &AnswerMeta::new(Tier::Scripted));
    let mut no_provider = AnswerMeta::new(Tier::Remote);
    no_provider.model = Some("m".into());
    sink.record_judged(Use::Scope, &Card { text: "c remote without provider".into() }, &question(), &answer(), &no_provider);
    let rows = rows(&db);
    let judges: Vec<_> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(judges, ["fallback", "scripted", "remote"]);
    for (card, _, _, source, sha) in &rows {
        assert_eq!(source, &None, "{card}");
        assert_eq!(sha.as_deref().map(str::len), Some(64), "{card}: question_sha is always set");
    }
}

#[test]
fn question_sha_is_stable_and_distinct() {
    let q = question();
    assert_eq!(question_sha(&q), question_sha(&q.clone()));
    assert_eq!(question_sha(&q), expected_question_sha(&q));
    let mut seen = vec![question_sha(&q)];
    let kind = Question { kind: Kind::Score, ..q.clone() };
    let text = Question { text: "which one?".into(), ..q.clone() };
    let option = Question { options: vec!["a".into(), "c".into()], ..q.clone() };
    for changed in [kind, text, option] {
        let sha = question_sha(&changed);
        assert!(!seen.contains(&sha), "a changed question kept its hash");
        seen.push(sha);
    }
    assert_eq!(card_sha("abc"), ABC_SHA);
    assert_eq!(card_sha("abc"), hex("abc"));
    assert_ne!(card_sha("abc"), card_sha("abd"));
}

#[test]
fn request_log_counts_the_share() {
    let (_dir, db) = open();
    for status in [RequestStatus::Ok, RequestStatus::RateLimited, RequestStatus::RateLimited] {
        record_request(&db, Source::Google, status, 4);
    }
    record_request(&db, Source::Jev, RequestStatus::Ok, 1);
    assert_eq!(rate_limited_share(&db, Source::Google, 0), Ok((2, 3)));
    assert_eq!(rate_limited_share(&db, Source::Jev, 0), Ok((0, 1)));
    assert_eq!(rate_limited_share(&db, Source::Google, now_ms() + 60_000), Ok((0, 0)));
}

#[test]
fn status_and_source_constraints_hold() {
    let (_dir, db) = open();
    let insert = |id: &'static str, source: &'static str, status: &'static str| {
        db.write(move |tx| {
            tx.execute(
                "INSERT INTO judge_requests (id, source, status, questions, created_at) VALUES (?1,?2,?3,1,0)",
                [id, source, status],
            )?;
            Ok(())
        })
    };
    insert("good", "google", "ok").expect("a valid row is accepted");
    assert!(insert("bad-source", "x", "ok").is_err(), "source x must be refused");
    assert!(insert("bad-status", "jev", "x").is_err(), "status x must be refused");
}
