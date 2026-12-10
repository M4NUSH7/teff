use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use teff_gate::ask::{AnswerSink, Asker, Use, unknown};
use teff_gate::card::CardBuilder;
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

#[derive(Default)]
struct Sink(Mutex<Vec<Use>>);
impl AnswerSink for Sink {
    fn record(&self, u: Use, _c: &Card, _q: &Question, _a: &Answer) {
        self.0.lock().unwrap().push(u);
    }
}
fn q() -> Question {
    Question {
        kind: Kind::Noul,
        text: "true?".into(),
        options: vec![],
    }
}
#[test]
fn ask_budget_absence_batch_script_and_every_answer_sink() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let sink = Arc::new(Sink::default());
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        count.fetch_add(1, Ordering::SeqCst);
        qs.iter()
            .map(|_| Answer {
                decoded: Decoded::Noul(true),
                probabilities: vec![0.9],
                checkpoint: "fixture".into(),
                cached: false,
            })
            .collect()
    }))
    .with_sink(sink.clone());
    assert!(ask.available());
    let card = Card {
        text: "small".into(),
    };
    let rows = ask.ask_batch(
        Use::Coverage,
        &[
            (card.clone(), vec![q(); 13]),
            (
                Card {
                    text: "word ".repeat(801),
                },
                vec![q()],
            ),
            (card.clone(), vec![q(); 2]),
        ],
    );
    assert!(
        rows[0]
            .iter()
            .chain(&rows[1])
            .all(|a| a.decoded == Decoded::Unknown
                && a.probabilities.is_empty()
                && a.checkpoint == "none")
    );
    assert_eq!(rows[2][0].probabilities, vec![0.9]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(sink.0.lock().unwrap().len(), 16);
    let ask = Asker::new(Arc::new(|s| s.len()), Some(sink.clone()));
    assert!(!ask.available());
    assert_eq!(
        ask.ask(Use::Scope, &card, &[q()])[0].decoded,
        Decoded::Unknown
    );
    assert_eq!(unknown(9).checkpoint, "none");
    assert_eq!(sink.0.lock().unwrap().len(), 17);
}
#[test]
fn scripted_empty_reply_becomes_unknown_and_is_recorded() {
    let sink = Arc::new(Sink::default());
    let ask = Asker::scripted(Arc::new(|_, _, _| vec![])).with_sink(sink.clone());
    assert!(ask.available());
    assert_eq!(
        ask.ask(
            Use::Coverage,
            &Card {
                text: "fact".into()
            },
            &[q()]
        )[0]
        .decoded,
        Decoded::Unknown
    );
    assert_eq!(sink.0.lock().unwrap().len(), 1);
}
#[test]
fn card_trims_lowest_priority_at_word_boundaries() {
    let count = Arc::new(|s: &str| s.split_whitespace().count());
    let mut card = CardBuilder::new(count, 8);
    card.field("low", "one two three four five six seven eight nine", 0)
        .field("high", "keep these words", 9);
    let text = card.build().text;
    assert!(text.contains("high: keep these words"));
    assert!(text.contains('…'));
    assert!(text.split_whitespace().count() <= 8);
    assert!(!text.contains("n…"));
    let mut card = CardBuilder::new(Arc::new(|s| s.chars().count()), 800);
    card.field("fact", &"word ".repeat(801), 0);
    let built = card.build();
    assert!(built.text.chars().count() <= 800);
    assert!(built.text.ends_with('…'));
    let mut card = CardBuilder::new(Arc::new(|s| s.len()), 0);
    card.field("long label", "one", 0);
    assert_eq!(card.build().text, "");
}
