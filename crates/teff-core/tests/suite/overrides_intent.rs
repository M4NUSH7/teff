//! The intent question and its card (phase 13 unit 03).

use std::sync::{Arc, Mutex};

use teff_core::overrides::{AskerIntent, INTENT_MIN_P, IntentOracle, IntentRequest};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

type Seen = Arc<Mutex<Vec<(Use, String, Vec<(bool, String)>)>>>;

fn intent(decoded: Decoded, p: f32) -> (AskerIntent, Seen) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let asker = Asker::scripted(Arc::new(move |use_: Use, card: &Card, qs: &[Question]| {
        let kinds = qs.iter().map(|q| (q.kind == Kind::Noul, q.text.clone())).collect();
        record.lock().unwrap().push((use_, card.text.clone(), kinds));
        let probabilities = if decoded == Decoded::Unknown { vec![] } else { vec![p] };
        vec![Answer { probabilities, decoded, checkpoint: "test".into(), cached: false }]
    }));
    (AskerIntent(Arc::new(asker)), seen)
}

async fn ask(o: &AskerIntent, user_text: &str) -> Option<bool> {
    o.authorises(IntentRequest { user_text, action: "git push --force origin x", rule: "git push is set to never" }).await
}

#[tokio::test]
async fn the_answer_maps_to_yes_no_or_unsure() {
    assert_eq!(INTENT_MIN_P, 0.8);
    assert_eq!(ask(&intent(Decoded::Noul(true), 0.95).0, "push it").await, Some(true));
    assert_eq!(ask(&intent(Decoded::Noul(true), 0.8).0, "push it").await, Some(true));
    assert_eq!(ask(&intent(Decoded::Noul(true), 0.7).0, "push it").await, None);
    assert_eq!(ask(&intent(Decoded::Noul(false), 0.1).0, "push it").await, Some(false));
    assert_eq!(ask(&intent(Decoded::Unknown, 0.5).0, "push it").await, None);
    assert_eq!(ask(&intent(Decoded::Choice(0), 0.9).0, "push it").await, None);
}

#[tokio::test]
async fn the_card_holds_the_user_text_and_the_harness_action() {
    let (oracle, seen) = intent(Decoded::Noul(true), 0.95);
    ask(&oracle, "please push the branch\nit is fine").await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (use_, card, questions) = &seen[0];
    assert_eq!(*use_, Use::OverrideIntent);
    assert!(card.contains("user message: please push the branch\nit is fine"), "{card}");
    assert!(card.contains("action: git push --force origin x"), "{card}");
    assert!(card.contains("rule: git push is set to never"), "{card}");
    assert_eq!(questions.len(), 1);
    assert!(questions[0].0, "the question is a Noul question");
    assert!(questions[0].1.starts_with("Does the user's message explicitly authorise exactly this action"));
}

#[tokio::test]
async fn a_long_text_is_cut_head_and_tail_and_the_card_stays_inside_800_tokens() {
    let (oracle, seen) = intent(Decoded::Noul(true), 0.95);
    let long = (0..2_000).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
    ask(&oracle, &long).await;
    let seen = seen.lock().unwrap();
    let card = &seen[0].1;
    let words: Vec<&str> = card.split_whitespace().collect();
    assert!(words.len() < 800, "{} words", words.len());
    for kept in ["w0", "w249", "w1850", "w1999"] {
        assert!(words.contains(&kept), "{kept} was cut");
    }
    for cut in ["w250", "w1000", "w1849"] {
        assert!(!words.contains(&cut), "{cut} was kept");
    }
    assert!(card.contains("action: git push --force origin x"), "{card}");
}

#[tokio::test]
async fn each_entry_of_a_turn_is_cut_on_its_own() {
    let (oracle, seen) = intent(Decoded::Noul(true), 0.95);
    let long = (0..1_000).map(|i| format!("a{i}")).collect::<Vec<_>>().join(" ");
    ask(&oracle, &format!("first entry\n\n{long}\n\nlast entry")).await;
    let card = seen.lock().unwrap()[0].1.clone();
    let words: Vec<&str> = card.split_whitespace().collect();
    assert!(card.contains("first entry"), "{card}");
    assert!(card.contains("last entry"), "{card}");
    assert!(words.contains(&"a0") && words.contains(&"a999") && !words.contains(&"a500"), "{card}");
}
