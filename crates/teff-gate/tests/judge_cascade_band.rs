//! The yes/no band edges: at or below low is no, at or above high is yes, strictly between is unsure.

use teff_gate::labels::answer_from_probabilities;
use teff_gate::protocol::{Decoded, Kind, Question, decode_with_band};

fn yes_no() -> Question {
    Question { kind: Kind::Noul, text: "q".into(), options: vec!["no".into(), "yes".into()] }
}

#[test]
fn a_probability_equal_to_low_is_no_and_equal_to_high_is_yes() {
    let band = (0.30, 0.90);
    assert_eq!(decode_with_band(Kind::Noul, &[0.30], band), Decoded::Noul(false));
    assert_eq!(decode_with_band(Kind::Noul, &[0.90], band), Decoded::Noul(true));
    let a = answer_from_probabilities(&yes_no(), vec![0.30], band, "m");
    assert_eq!(a.decoded, Decoded::Noul(false));
    let a = answer_from_probabilities(&yes_no(), vec![0.90], band, "m");
    assert_eq!(a.decoded, Decoded::Noul(true));
}

#[test]
fn a_probability_strictly_between_the_edges_is_unsure_and_keeps_its_value() {
    let band = (0.30, 0.90);
    for p in [0.31_f32, 0.60, 0.89] {
        let a = answer_from_probabilities(&yes_no(), vec![p], band, "m");
        assert_eq!(a.decoded, Decoded::Unknown, "p {p}");
        assert_eq!(a.probabilities, vec![p]);
    }
}

mod malformed {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use teff_gate::ask::{Asker, Use};
    use teff_gate::judge::{
        Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Redactor, ReviewReply, ReviewRequest, Reviewer, Tier,
    };
    use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

    struct Remote(Vec<Answer>);
    impl Judge for Remote {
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
            reqs.iter()
                .map(|_| {
                    Ok(JudgeReply {
                        answers: self.0.clone(),
                        usage: None,
                        provider: "prov".into(),
                        model: "judge-model".into(),
                        latency_ms: 1,
                    })
                })
                .collect()
        }
    }

    struct Review(AtomicUsize);
    impl Reviewer for Review {
        fn review_batch(&self, reqs: &[ReviewRequest<'_>]) -> Vec<Result<ReviewReply, JudgeError>> {
            self.0.fetch_add(reqs.len(), Ordering::SeqCst);
            reqs.iter().map(|_| Ok(ReviewReply { decoded: Decoded::Choice(0), model: "r".into() })).collect()
        }
    }

    struct Mask;
    impl Redactor for Mask {
        fn redact(&self, text: &str) -> String {
            text.to_owned()
        }
    }

    fn choice() -> Question {
        Question { kind: Kind::Choice, text: "which?".into(), options: vec!["a".into(), "b".into(), "c".into()] }
    }

    fn unknown(p: Vec<f32>) -> Answer {
        Answer { probabilities: p, decoded: Decoded::Unknown, checkpoint: "judge-model".into(), cached: false }
    }

    fn sent(p: Vec<f32>) -> usize {
        let review = Arc::new(Review(AtomicUsize::new(0)));
        let ask = Asker::new(Arc::new(|s| s.split_whitespace().count()), None);
        ask.set_remote(Arc::new(Remote(vec![unknown(p)])));
        ask.set_redactor(Arc::new(Mask));
        ask.set_reviewer(review.clone());
        ask.ask(Use::Difficulty, &Card { text: "c".into() }, &[choice()]);
        review.0.load(Ordering::SeqCst)
    }

    #[test]
    fn a_distribution_that_fails_the_check_is_never_cascaded() {
        assert_eq!(sent(vec![0.1, 0.1, 0.1]), 0, "sum 0.3");
        assert_eq!(sent(vec![1.5, 0.0, 0.0]), 0, "above 1");
    }

    #[test]
    fn a_valid_but_undecided_distribution_is_cascaded() {
        assert_eq!(sent(vec![0.4, 0.35, 0.25]), 1);
    }
}
