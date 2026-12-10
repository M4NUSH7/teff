//! The decision recorder: a recording wrapper and a replay judge that answers from the file alone.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use teff_core::judge_record::{RecordingJudge, ReplayJudge, card_hash, question_hash};
use teff_core::sha::sha256_hex;
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

/// A scripted inner judge: Noul questions get the current verdict, the other kinds fixed answers.
struct Scripted {
    source: String,
    model: String,
    verdict: Mutex<bool>,
    fail: Mutex<Option<JudgeError>>,
}

impl Scripted {
    fn new(source: &str, model: &str) -> Arc<Scripted> {
        Arc::new(Scripted { source: source.into(), model: model.into(), verdict: Mutex::new(true), fail: Mutex::new(None) })
    }
}

fn answer_for(q: &Question, verdict: bool) -> Answer {
    let (probabilities, decoded) = match q.kind {
        Kind::Choice => (vec![0.123_456_79_f32, 0.876_543_2], Decoded::Choice(1)),
        Kind::Score => (vec![0.012_345_68_f32, 0.3, 0.687_654_3], Decoded::Score(2)),
        Kind::Noul if verdict => (vec![0.987_654_3_f32], Decoded::Noul(true)),
        Kind::Noul => (vec![0.012_345_68_f32], Decoded::Noul(false)),
    };
    Answer { probabilities, decoded, checkpoint: format!("ckpt-{}", q.kind.type_name()), cached: false }
}

impl Judge for Scripted {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 6000 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        let verdict = *self.verdict.lock().unwrap();
        let fail = *self.fail.lock().unwrap();
        reqs.iter()
            .map(|r| match fail {
                Some(e) => Err(e),
                None => Ok(JudgeReply {
                    answers: r.questions.iter().map(|q| answer_for(q, verdict)).collect(),
                    usage: None,
                    provider: self.source.clone(),
                    model: self.model.clone(),
                    latency_ms: 7,
                }),
            })
            .collect()
    }
    fn describe(&self) -> Option<(String, String)> {
        Some((self.source.clone(), self.model.clone()))
    }
}

fn question(kind: Kind, text: &str, options: &[&str]) -> Question {
    Question { kind, text: text.into(), options: options.iter().map(|o| o.to_string()).collect() }
}

fn card(text: &str) -> Card {
    Card { text: text.into() }
}

fn request<'a>(card: &'a Card, questions: &'a [Question]) -> JudgeRequest<'a> {
    JudgeRequest { use_: Use::Coverage, card, questions, context: None }
}

fn path_in(dir: &Path) -> PathBuf {
    dir.join("recordings").join("answers.jsonl")
}

fn lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// Records one request of one Noul question through a fresh recorder and returns its card and question.
fn record_one(inner: &Arc<Scripted>, path: &Path) -> (Card, Vec<Question>) {
    let recorder = RecordingJudge::new(inner.clone(), path.to_path_buf());
    let (c, qs) = (card("the card"), vec![question(Kind::Noul, "is it done", &[])]);
    let out = recorder.ask_batch(&[request(&c, &qs)]);
    assert!(out[0].is_ok());
    (c, qs)
}

#[test]
fn hashes_are_stable_and_distinct() {
    let q = question(Kind::Choice, "which one", &["a: first", "b: second"]);
    assert_eq!(question_hash(&q), question_hash(&q.clone()));
    let other_option = question(Kind::Choice, "which one", &["a: first", "b: other"]);
    let other_kind = question(Kind::Score, "which one", &["a: first", "b: second"]);
    assert_ne!(question_hash(&q), question_hash(&other_option));
    assert_ne!(question_hash(&q), question_hash(&other_kind));
    assert_eq!(question_hash(&q), sha256_hex(b"choice\nwhich one\na: first\nb: second"));
    let (c1, c2) = (card("one card"), card("another card"));
    assert_ne!(card_hash(&c1), card_hash(&c2));
    assert_eq!(card_hash(&c1), sha256_hex(b"one card"));
    for hash in [question_hash(&q), question_hash(&other_kind), card_hash(&c1)] {
        assert!(is_hex64(&hash), "{hash}");
    }
}

#[test]
fn a_recorded_batch_replays_to_the_same_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    let inner = Scripted::new("srcA", "modelB");
    let recorder = RecordingJudge::new(inner.clone(), path.clone());
    let (c1, c2) = (card("first card"), card("second card"));
    let q1 = vec![question(Kind::Choice, "which", &["a: x", "b: y"]), question(Kind::Noul, "is it", &[])];
    let q2 = vec![question(Kind::Score, "how bad", &["0: none", "1: some", "2: much"])];
    let reqs = [request(&c1, &q1), request(&c2, &q2)];
    let live = recorder.ask_batch(&reqs);
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(Result::is_ok));
    assert_eq!(lines(&path).len(), 3);

    let replay = ReplayJudge::load(&path, "srcA", "modelB").unwrap();
    assert_eq!(replay.len(), 3);
    assert!(!replay.is_empty());
    let replayed = replay.ask_batch(&reqs);
    assert_eq!(replayed.len(), 2);
    for (live, back) in live.iter().zip(&replayed) {
        let (live, back) = (live.as_ref().unwrap(), back.as_ref().unwrap());
        assert_eq!(live.answers, back.answers);
        for (a, b) in live.answers.iter().zip(&back.answers) {
            assert_eq!(a.probabilities, b.probabilities);
            assert_eq!(a.decoded, b.decoded);
            assert_eq!(a.checkpoint, b.checkpoint);
            assert!(!b.cached);
        }
        assert_eq!((back.provider.as_str(), back.model.as_str(), back.latency_ms), ("srcA", "modelB", 0));
        assert!(back.usage.is_none());
    }
    assert!(replay.misses().is_empty());
}

#[test]
fn the_first_answer_for_a_key_stands() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    let inner = Scripted::new("srcA", "modelB");
    let recorder = RecordingJudge::new(inner.clone(), path.clone());
    let (c, qs) = (card("the card"), vec![question(Kind::Noul, "is it done", &[])]);
    let first = recorder.ask_batch(&[request(&c, &qs)]);
    *inner.verdict.lock().unwrap() = false;
    let second = recorder.ask_batch(&[request(&c, &qs)]);
    assert_eq!(second[0].as_ref().unwrap().answers[0].decoded, Decoded::Noul(false), "the live answer is returned as it is");
    assert_eq!(lines(&path).len(), 1);
    let replay = ReplayJudge::load(&path, "srcA", "modelB").unwrap();
    let back = replay.ask_batch(&[request(&c, &qs)]);
    assert_eq!(back[0].as_ref().unwrap().answers, first[0].as_ref().unwrap().answers);
    assert_eq!(back[0].as_ref().unwrap().answers[0].decoded, Decoded::Noul(true));
}

#[test]
fn a_missing_key_is_unavailable_and_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    record_one(&Scripted::new("srcA", "modelB"), &path);
    let replay = ReplayJudge::load(&path, "srcA", "modelB").unwrap();
    let (c, qs) = (card("an unrecorded card"), vec![question(Kind::Noul, "never asked", &[])]);
    let want = format!("{}/{}", question_hash(&qs[0]), card_hash(&c));
    for _ in 0..2 {
        let out = replay.ask_batch(&[request(&c, &qs)]);
        assert_eq!(out[0].as_ref().unwrap_err(), &JudgeError::Unavailable("no recording"));
    }
    assert_eq!(replay.misses(), vec![want]);
}

#[test]
fn replay_describes_itself_as_the_source_and_model() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    record_one(&Scripted::new("srcA", "modelB"), &path);
    let replay = ReplayJudge::load(&path, "srcA", "modelB").unwrap();
    assert_eq!(replay.describe(), Some(("srcA".to_string(), "modelB".to_string())));
    assert_eq!(replay.tier(), Tier::Remote);
    assert!(!replay.leaves_machine());
    assert!(replay.usable());
    assert_eq!(replay.limits(), Limits { max_questions: 12, max_card_tokens: 800 });
}

#[test]
fn a_bad_line_names_its_number() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    record_one(&Scripted::new("srcA", "modelB"), &path);
    let first = lines(&path).remove(0);
    fs::write(&path, format!("{first}\nthis is not json\n")).unwrap();
    let err = ReplayJudge::load(&path, "srcA", "modelB").expect_err("a bad line is refused");
    assert!(err.contains("line 2"), "{err}");
}

#[test]
fn a_different_model_does_not_match() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    let (c, qs) = record_one(&Scripted::new("srcA", "m1"), &path);
    let same = ReplayJudge::load(&path, "srcA", "m1").unwrap();
    assert!(same.ask_batch(&[request(&c, &qs)])[0].is_ok());
    let other = ReplayJudge::load(&path, "srcA", "m2").unwrap();
    let out = other.ask_batch(&[request(&c, &qs)]);
    assert_eq!(out[0].as_ref().unwrap_err(), &JudgeError::Unavailable("no recording"));
    assert_eq!(other.misses().len(), 1);
}

#[test]
#[should_panic(expected = "no recording")]
fn strict_replay_panics_on_a_miss() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    record_one(&Scripted::new("srcA", "modelB"), &path);
    let strict = ReplayJudge::load(&path, "srcA", "modelB").unwrap().strict();
    let (c, qs) = (card("an unrecorded card"), vec![question(Kind::Noul, "never asked", &[])]);
    let _ = strict.ask_batch(&[request(&c, &qs)]);
}

#[test]
fn an_error_from_the_inner_judge_records_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let path = path_in(tmp.path());
    let inner = Scripted::new("srcA", "modelB");
    *inner.fail.lock().unwrap() = Some(JudgeError::Timeout);
    let recorder = RecordingJudge::new(inner.clone(), path.clone());
    let (c, qs) = (card("the card"), vec![question(Kind::Noul, "is it done", &[])]);
    let out = recorder.ask_batch(&[request(&c, &qs)]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].as_ref().unwrap_err(), &JudgeError::Timeout);
    assert!(lines(&path).is_empty());
}
