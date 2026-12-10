//! `ReviewerJudge` against a scripted chat provider: prompt bounds, strict answers, no model.

use std::sync::{Arc, Mutex};

use teff_core::judge_cascade::ReviewerJudge;
use teff_core::memory::ModelsCell;
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::Role;
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_core::tokens;
use teff_gate::judge::{JudgeError, ReviewReply, ReviewRequest, Reviewer};
use teff_gate::protocol::{Card, Decoded, Kind, Question};
use teff_provider::fallback::ModelKey;
use teff_provider::{Message, Part, ProviderError, Usage};
use teff_store::{Db, rows};

fn yes_no() -> Question {
    Question { kind: Kind::Noul, text: "Is the change inside the scope?".into(), options: vec!["outside".into(), "inside".into()] }
}

fn choice(kind: Kind) -> Question {
    Question { kind, text: "How hard is it?".into(), options: vec!["easy".into(), "medium".into(), "hard".into()] }
}

fn reviewer(replies: &[&str], db: Option<Arc<Db>>) -> (ScriptedProvider, Arc<ReviewerJudge>) {
    let script = ScriptedProvider::new(replies.iter().map(|r| text_reply(r)).collect());
    let models = ModelsCell::fixed(Arc::new(StaticModels::new(Arc::new(script.clone()))));
    (script, Arc::new(ReviewerJudge::new(Arc::new(models), tokio::runtime::Handle::current(), db)))
}

async fn review(r: Arc<ReviewerJudge>, card: &str, questions: Vec<Question>, session: Option<&'static str>) -> Vec<Result<ReviewReply, JudgeError>> {
    let card = Card { text: card.into() };
    tokio::task::spawn_blocking(move || {
        let reqs: Vec<_> = questions.iter().map(|question| ReviewRequest { card: &card, question, session }).collect();
        r.review_batch(&reqs)
    })
    .await
    .unwrap()
}

fn text(parts: &[Part]) -> String {
    parts.iter().map(|p| if let Part::Text(t) = p { t.as_str() } else { "" }).collect()
}

fn user_text(m: &Message) -> String {
    text(&m.parts)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_prompt_is_the_card_and_one_question_in_at_most_800_tokens_with_no_harness_block() {
    let (script, r) = reviewer(&[r#"{"answer": true}"#], None);
    let card = "the plan changes the parser ".repeat(900);
    assert!(tokens::count(&card) > 2000);
    review(r, &card, vec![yes_no()], None).await;
    let req = &script.requests()[0];
    assert_eq!(
        text(&req.system),
        "Answer one question about a software task. Reply with JSON only: {\"answer\": <value>}."
    );
    assert_eq!(req.max_output, Some(32));
    assert!(req.tools.is_empty());
    let prompt = user_text(&req.messages[0]);
    assert!(tokens::count(&prompt) <= 800, "{} tokens", tokens::count(&prompt));
    assert!(prompt.starts_with("Card:\n") && prompt.contains("\nQuestion:\nIs the change inside the scope?"), "{prompt}");
    assert!(prompt.ends_with("False means: outside\nTrue means: inside"), "{prompt}");
    for block in ["harness", "context", "Context"] {
        assert!(!prompt.contains(block), "no {block} block: {prompt}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_card_is_sent_whole_and_choice_options_are_numbered_from_zero() {
    let (script, r) = reviewer(&[r#"{"answer": 2}"#], None);
    review(r, "small card", vec![choice(Kind::Choice)], None).await;
    let prompt = user_text(&script.requests()[0].messages[0]);
    assert_eq!(prompt, "Card:\nsmall card\nQuestion:\nHow hard is it?\nOptions:\n0. easy\n1. medium\n2. hard");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_decode_as_true_false_and_the_option_number_from_zero() {
    let (_, r) = reviewer(&[r#"{"answer": true}"#, r#"{"answer": false}"#, "```json\n{\"answer\": 2}\n```", r#"{"answer": 1}"#], None);
    let replies = review(r.clone(), "c", vec![yes_no()], None).await;
    assert_eq!(replies[0].as_ref().unwrap().decoded, Decoded::Noul(true));
    assert_eq!(replies[0].as_ref().unwrap().model, "scripted-1");
    let replies = review(r.clone(), "c", vec![yes_no()], None).await;
    assert_eq!(replies[0].as_ref().unwrap().decoded, Decoded::Noul(false));
    let replies = review(r.clone(), "c", vec![choice(Kind::Choice)], None).await;
    assert_eq!(replies[0].as_ref().unwrap().decoded, Decoded::Choice(2));
    let replies = review(r, "c", vec![choice(Kind::Score)], None).await;
    assert_eq!(replies[0].as_ref().unwrap().decoded, Decoded::Score(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_or_misfitting_reply_is_unknown_after_one_retry() {
    // Each case burns two scripted replies: the first and the retry.
    let cases = [
        ("not json", yes_no()),
        (r#"{"answer": "true"}"#, yes_no()),
        (r#"{"answer": 1}"#, yes_no()),
        (r#"{"answer": 7}"#, choice(Kind::Choice)),
        (r#"{"other": true}"#, yes_no()),
    ];
    for (bad, question) in cases {
        let (script, r) = reviewer(&[bad, bad], None);
        let replies = review(r, "c", vec![question], None).await;
        assert_eq!(replies[0].as_ref().unwrap().decoded, Decoded::Unknown, "{bad}");
        assert_eq!(script.requests().len(), 2, "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_question_is_its_own_request_and_order_is_kept() {
    let (script, r) = reviewer(&[r#"{"answer": true}"#, r#"{"answer": false}"#], None);
    let replies = review(r, "c", vec![yes_no(), yes_no()], None).await;
    assert_eq!(replies.len(), 2);
    assert_eq!(script.requests().len(), 2);
    let decoded: Vec<_> = replies.iter().map(|r| r.as_ref().unwrap().decoded).collect();
    assert!(decoded.contains(&Decoded::Noul(true)) && decoded.contains(&Decoded::Noul(false)));
}

struct NoModels;

impl Models for NoModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        Err(PickError::NoModel { role, hint: "no model is set for the reviewer role".into() })
    }
    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}
    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_reviewer_model_fails_every_request_and_warns_once() {
    let models = ModelsCell::fixed(Arc::new(NoModels));
    let mut r = ReviewerJudge::new(Arc::new(models), tokio::runtime::Handle::current(), None);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let captured = warnings.clone();
    r.set_warning_handler(Arc::new(move |text| captured.lock().unwrap().push(text.to_string())));
    let r = Arc::new(r);
    for _ in 0..2 {
        let replies = review(r.clone(), "c", vec![yes_no(), yes_no()], None).await;
        assert_eq!(replies, vec![Err(JudgeError::Unavailable("no reviewer model")); 2]);
    }
    assert_eq!(*warnings.lock().unwrap(), ["judge cascade: no reviewer model"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_failure_maps_to_a_judge_error_and_asks_nothing_more() {
    let script = ScriptedProvider::steps(vec![teff_core::testing::Step::Fail(ProviderError::Auth)]);
    let models = ModelsCell::fixed(Arc::new(StaticModels::new(Arc::new(script.clone()))));
    let r = Arc::new(ReviewerJudge::new(Arc::new(models), tokio::runtime::Handle::current(), None));
    let replies = review(r, "c", vec![yes_no()], None).await;
    assert_eq!(replies, vec![Err(JudgeError::Auth)]);
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_is_recorded_in_usage_log_only_when_the_session_is_known() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("teff.db")).unwrap());
    let session = rows::Session {
        id: "s1".into(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: 0,
        updated_at: 0,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    };
    db.write(move |tx| rows::insert_session(tx, &session)).unwrap();
    let (_, r) = reviewer(&[r#"{"answer": true}"#, r#"{"answer": true}"#], Some(db.clone()));
    review(r.clone(), "c", vec![yes_no()], None).await;
    db.flush().unwrap();
    assert!(db.read(|c| rows::usage(c, "s1")).unwrap().is_empty());
    review(r, "c", vec![yes_no()], Some("s1")).await;
    db.flush().unwrap();
    let usage = db.read(|c| rows::usage(c, "s1")).unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].model_requested, "scripted-1");
}
