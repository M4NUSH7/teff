//! Quotable arms in the bench summary, and unambiguous keys and filtering in the decision recorder.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use teff_core::bench_summary::{Sample, summarize};
use teff_core::judge_record::{RecordingJudge, ReplayJudge};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

fn sample(run: u32, scored: bool, solved: bool) -> Sample {
    Sample {
        label: "Baseline".into(), task: "t".into(), run, scored, solved, cost_usd: 0.30, unpriced_calls: 0,
        turns: Some(1), input: 0, output: 0, cache_read: 0, cache_write: 0, seconds: 1.0,
    }
}

#[test]
fn quotable_needs_three_runs_that_solved_a_task() {
    let lucky: Vec<Sample> = (1..=5).map(|run| sample(run, true, run == 5)).collect();
    let out = summarize(&lucky);
    assert_eq!(out[0].runs, 5);
    assert!(!out[0].quotable, "one solving run of five is not quotable");
    let two: Vec<Sample> = (1..=5).map(|run| sample(run, true, run <= 2)).collect();
    assert!(!summarize(&two)[0].quotable, "two solving runs are not quotable");
    let three: Vec<Sample> = (1..=5).map(|run| sample(run, true, run <= 3)).collect();
    assert!(summarize(&three)[0].quotable);
}

#[test]
fn quotable_needs_runs_of_the_same_scored_size() {
    let mut partial: Vec<Sample> = (1..=3).map(|run| sample(run, true, true)).collect();
    partial.push(sample(1, true, true));
    let out = summarize(&partial);
    assert_eq!(out[0].runs, 3);
    assert!(!out[0].quotable, "runs of different sizes are not quotable");

    let mut unscored: Vec<Sample> = (1..=3).map(|run| sample(run, true, true)).collect();
    unscored.push(sample(4, false, false));
    let out = summarize(&unscored);
    assert_eq!(out[0].runs, 3, "a run with no scored sample is not a run");
    assert!(!out[0].quotable);
    assert_eq!(out[0].solved, Some(1.0));
    assert_eq!(out[0].seconds, Some(1.0), "an unscored run adds no zero to the other medians");
}

/// An inner judge that answers every question with yes under its own source and model.
struct Named(&'static str, &'static str);

impl Judge for Named {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 800 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|req| {
                let answer = Answer {
                    probabilities: vec![0.9],
                    decoded: Decoded::Noul(true),
                    checkpoint: format!("{} {}", self.0, self.1),
                    cached: false,
                };
                Ok(JudgeReply {
                    answers: req.questions.iter().map(|_| answer.clone()).collect(),
                    usage: None,
                    provider: self.0.into(),
                    model: self.1.into(),
                    latency_ms: 1,
                })
            })
            .collect()
    }
    fn describe(&self) -> Option<(String, String)> {
        Some((self.0.into(), self.1.into()))
    }
}

fn parts() -> (Card, Vec<Question>) {
    let question = Question { kind: Kind::Noul, text: "is it done".into(), options: Vec::new() };
    (Card { text: "the card".into() }, vec![question])
}

fn record(source: &'static str, model: &'static str, path: &Path) {
    let (card, questions) = parts();
    let recorder = RecordingJudge::new(Arc::new(Named(source, model)), path.to_path_buf());
    let out = recorder.ask_batch(&[JudgeRequest { use_: Use::Coverage, card: &card, questions: &questions, context: None }]);
    assert!(out[0].is_ok());
}

fn replayed_checkpoint(path: &Path, source: &str, model: &str) -> Result<String, JudgeError> {
    let (card, questions) = parts();
    let replay = ReplayJudge::load(path, source, model).unwrap();
    let mut out = replay.ask_batch(&[JudgeRequest { use_: Use::Coverage, card: &card, questions: &questions, context: None }]);
    out.remove(0).map(|reply| reply.answers[0].checkpoint.clone())
}

#[test]
fn a_slash_cannot_move_between_source_and_model() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("answers.jsonl");
    record("or", "x/y", &path);
    record("or/x", "y", &path);
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2, "both answers are recorded");
    assert_eq!(replayed_checkpoint(&path, "or", "x/y"), Ok("or x/y".to_string()));
    assert_eq!(replayed_checkpoint(&path, "or/x", "y"), Ok("or/x y".to_string()));
}

#[test]
fn an_unknown_kind_of_another_model_does_not_fail_the_load() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("answers.jsonl");
    record("srcA", "m1", &path);
    let first = fs::read_to_string(&path).unwrap();
    let other = r#"{"source":"srcA","model":"m2","question":"q","card":"c","probabilities":[],"decoded":{"kind":"later","value":1},"checkpoint":"k"}"#;
    fs::write(&path, format!("{first}{other}\n")).unwrap();
    assert_eq!(replayed_checkpoint(&path, "srcA", "m1"), Ok("srcA m1".to_string()));
    let err = ReplayJudge::load(&path, "srcA", "m2").expect_err("the matching model still refuses it");
    assert!(err.contains("unknown kind later"), "{err}");
}
