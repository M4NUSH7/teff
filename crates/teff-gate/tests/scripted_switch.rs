use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};
use teff_gate::ask::{Asker, ScriptedUseCount, Use, scripted_counts, scripted_use_counts, reset_scripted_counts, unknown};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

static SERIAL: Mutex<()> = Mutex::new(());

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) { reset_scripted_counts(); }
}

#[test]
fn counts_every_question_and_an_absent_asker_skips_all() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let _restore = Restore;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        seen.fetch_add(1, Ordering::SeqCst);
        qs.iter().enumerate().map(|(i, _)| if i == 0 {
            Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false }
        } else { unknown(0) }).collect()
    }));
    let card = Card { text: "small task".into() };
    let q = Question { kind: Kind::Noul, text: "needs a plan?".into(), options: vec![] };
    reset_scripted_counts();
    let answers = ask.ask(Use::NeedsPlan, &card, &[q.clone(), q.clone()]);
    assert_eq!(answers[0].decoded, Decoded::Noul(true));
    assert_eq!(answers[1].decoded, Decoded::Unknown);
    assert_eq!(scripted_counts(), (2, 1));
    assert_eq!(scripted_use_counts(), vec![(Use::NeedsPlan, ScriptedUseCount { questions: 2, unknown: 1, skipped: 0 })]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    reset_scripted_counts();
    assert!(ask.available());
    let absent = Asker::new(Arc::new(|s| s.len()), None);
    assert!(!absent.available());
    assert_eq!(absent.ask(Use::ShellRisk, &card, std::slice::from_ref(&q))[0].decoded, Decoded::Unknown);
    assert_eq!(scripted_counts(), (1, 1));
    assert_eq!(scripted_use_counts(), vec![(Use::ShellRisk, ScriptedUseCount { questions: 1, unknown: 1, skipped: 1 })]);
    let rows = ask.ask_batch(Use::Coverage, &[(card.clone(), vec![q.clone(); 2]), (card.clone(), vec![q.clone(); 13])]);
    assert_eq!(rows[0][0].decoded, Decoded::Noul(true));
    assert!(rows[1].iter().all(|a| a.decoded == Decoded::Unknown));
    assert_eq!(scripted_counts(), (16, 15));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    reset_scripted_counts();
    assert_eq!(scripted_counts(), (0, 0));
    assert!(scripted_use_counts().is_empty());
}

#[test]
fn a_question_in_flight_across_a_reset_is_not_counted() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let _restore = Restore;
    reset_scripted_counts();
    let calls = AtomicUsize::new(0);
    let slow = Asker::scripted(Arc::new(move |_, _, qs| {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 { reset_scripted_counts(); }
        qs.iter().map(|_| unknown(0)).collect()
    }));
    let card = Card { text: "prompt: hello".into() };
    let q = Question { kind: Kind::Noul, text: "needs a plan?".into(), options: vec![] };
    slow.ask(Use::NeedsPlan, &card, std::slice::from_ref(&q));
    assert_eq!(scripted_counts(), (0, 0));
    assert!(scripted_use_counts().is_empty());
    slow.ask(Use::NeedsPlan, &card, &[q.clone(), q]);
    assert_eq!(scripted_counts(), (2, 2));
    assert_eq!(scripted_use_counts(), vec![(Use::NeedsPlan, ScriptedUseCount { questions: 2, unknown: 2, skipped: 0 })]);
}

#[test]
fn per_use_counts_split_and_sort_uses_and_count_skipped_questions() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let _restore = Restore;
    reset_scripted_counts();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        seen.fetch_add(1, Ordering::SeqCst);
        qs.iter().map(|_| unknown(0)).collect()
    })).with_counter(Arc::new(|s| s.len()));
    let q = Question { kind: Kind::Noul, text: "in scope?".into(), options: vec![] };
    let card = Card { text: "small".into() };
    let long = Card { text: "x".repeat(801) };
    ask.ask_batch(Use::Scope, &[(card.clone(), vec![q.clone()]), (long, vec![q.clone(); 2])]);
    ask.ask(Use::NeedsPlan, &card, std::slice::from_ref(&q));
    let too_many = vec![q.clone(); 13];
    ask.ask(Use::Scope, &card, &too_many);
    Asker::new(Arc::new(|s| s.len()), None).ask(Use::Coverage, &card, std::slice::from_ref(&q));
    ask.ask(Use::Narration, &card, &[]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(scripted_counts(), (18, 18));
    assert_eq!(scripted_use_counts(), vec![
        (Use::NeedsPlan, ScriptedUseCount { questions: 1, unknown: 1, skipped: 0 }),
        (Use::Coverage, ScriptedUseCount { questions: 1, unknown: 1, skipped: 1 }),
        (Use::Scope, ScriptedUseCount { questions: 16, unknown: 16, skipped: 15 }),
    ]);
    reset_scripted_counts();
    assert_eq!(scripted_counts(), (0, 0));
    assert!(scripted_use_counts().is_empty());
}

#[test]
fn a_returned_row_shorter_than_the_questions_counts_the_unfilled_slots_as_skipped() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let _restore = Restore;
    reset_scripted_counts();
    let short = Asker::scripted(Arc::new(|_, _, _| {
        vec![Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false }]
    }));
    let card = Card { text: "small task".into() };
    let q = Question { kind: Kind::Noul, text: "needs a plan?".into(), options: vec![] };
    let answers = short.ask(Use::NeedsPlan, &card, &[q.clone(), q.clone(), q]);
    assert_eq!(answers[0].decoded, Decoded::Noul(true));
    assert_eq!(answers[1].decoded, Decoded::Unknown);
    assert_eq!(answers[2].decoded, Decoded::Unknown);
    assert_eq!(scripted_use_counts(), vec![(Use::NeedsPlan, ScriptedUseCount { questions: 3, unknown: 2, skipped: 2 })]);
}
