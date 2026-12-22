//! A paste that arrives as keys is told from typing by its timing.

use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use crate::tui::input;

fn key(c: char) -> CtEvent {
    CtEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

fn sample(len: usize) -> String {
    ('a'..='z').cycle().take(len).collect()
}

/// Sends `text` one key per `gap`; spins because a sleep of 1 ms lasts about 16 ms on Windows.
fn typist(text: String, gap: Duration) -> mpsc::UnboundedReceiver<CtEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    thread::spawn(move || {
        for c in text.chars() {
            let due = Instant::now() + gap;
            if gap >= Duration::from_millis(20) {
                thread::sleep(gap);
            }
            while Instant::now() < due {
                std::hint::spin_loop();
            }
            if tx.send(key(c)).is_err() {
                return;
            }
        }
    });
    rx
}

fn append(got: &mut String, event: CtEvent) {
    match event {
        CtEvent::Paste(piece) => got.push_str(&piece),
        CtEvent::Key(KeyEvent { code: KeyCode::Char(c), .. }) => got.push(c),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn keys_one_millisecond_apart_come_back_as_one_paste() {
    let text = sample(200);
    let mut keys = typist(text.clone(), Duration::from_millis(1));
    let mut state = Default::default();
    let first = input::next(&mut keys, &mut state).await;
    assert_eq!(first, Some(CtEvent::Paste(text)), "the whole burst is one paste");
}

#[tokio::test(flavor = "current_thread")]
async fn keys_fifty_milliseconds_apart_come_back_as_keys() {
    let mut keys = typist("abcde".to_owned(), Duration::from_millis(50));
    let mut state = Default::default();
    let mut got = Vec::new();
    while let Some(event) = input::next(&mut keys, &mut state).await {
        got.push(event);
    }
    assert_eq!(got, "abcde".chars().map(key).collect::<Vec<_>>());
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_next_halfway_loses_no_key() {
    let text = sample(200);
    let mut keys = typist(text.clone(), Duration::from_millis(1));
    let mut state = Default::default();
    let mut got = String::new();
    // The burst lasts 200 ms, so this drops a `next` that is still collecting it.
    if let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(50), input::next(&mut keys, &mut state)).await {
        append(&mut got, event);
    }
    while let Some(event) = input::next(&mut keys, &mut state).await {
        append(&mut got, event);
    }
    assert_eq!(got, text);
}

/// Every event `next` gives for keys that all wait in the channel, each with its arrival in milliseconds.
async fn read_waiting(sent: Vec<(CtEvent, u64)>) -> Vec<CtEvent> {
    let (tx, mut keys) = mpsc::unbounded_channel();
    let start = tokio::time::Instant::now();
    for (event, ms) in sent {
        tx.send(input::Arrived::new(event, start + Duration::from_millis(ms))).unwrap();
    }
    drop(tx);
    let mut state = Default::default();
    let mut got = Vec::new();
    while let Some(event) = input::next(&mut keys, &mut state).await {
        got.push(event);
    }
    got
}

#[tokio::test(flavor = "current_thread")]
async fn typed_keys_that_waited_for_a_busy_screen_stay_keys() {
    let typed: Vec<CtEvent> = sample(20).chars().map(key).collect();
    let sent = typed.iter().cloned().zip((0..).map(|i| i * 60)).collect();
    assert_eq!(read_waiting(sent).await, typed);
}

#[tokio::test(flavor = "current_thread")]
async fn a_paste_and_the_keys_around_it_that_waited_are_told_apart() {
    let enter = CtEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut sent = vec![(key('x'), 0)];
    sent.extend(sample(24).chars().map(|c| (key(c), 60)));
    sent.push((enter.clone(), 120));
    assert_eq!(read_waiting(sent).await, vec![key('x'), CtEvent::Paste(sample(24)), enter]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_paste_that_stalls_for_a_moment_is_still_one_paste() {
    // the console hands a long paste over in parts; the longest pause measured between two of them is 98 ms
    let sent = sample(200).chars().map(key).zip((0u64..).map(|i| i.saturating_sub(90) / 10 * 98)).collect();
    assert_eq!(read_waiting(sent).await, vec![CtEvent::Paste(sample(200))]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_line_break_after_a_stall_inside_a_paste_does_not_send_half_of_it() {
    let enter = CtEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut sent: Vec<(CtEvent, u64)> = sample(24).chars().map(|c| (key(c), 0)).collect();
    sent.push((enter.clone(), 98));
    sent.extend(sample(24).chars().map(|c| (key(c), 99)));
    sent.push((enter.clone(), 159));
    let whole = format!("{0}\n{0}", sample(24));
    assert_eq!(read_waiting(sent).await, vec![CtEvent::Paste(whole), enter]);
}
