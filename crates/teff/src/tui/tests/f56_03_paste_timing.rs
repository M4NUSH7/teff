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

#[tokio::test(flavor = "current_thread")]
async fn a_paste_that_stalls_for_a_moment_is_still_one_paste() {
    let (tx, mut keys) = mpsc::unbounded_channel();
    let text = sample(200);
    let sent = text.clone();
    thread::spawn(move || {
        for (i, c) in sent.chars().enumerate() {
            // the console hands a long paste over in parts, with a timer tick or two between them
            if i >= 100 && i % 10 == 0 {
                thread::sleep(Duration::from_millis(20));
            }
            if tx.send(key(c)).is_err() {
                return;
            }
        }
    });
    let mut state = Default::default();
    assert_eq!(input::next(&mut keys, &mut state).await, Some(CtEvent::Paste(text)));
}
