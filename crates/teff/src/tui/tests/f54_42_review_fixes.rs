//! Fixes of the review of 54-W2: key releases in a paste, chips across history, the window after a model change, `/exit`.

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Size;
use std::time::Instant;
use teff_core::protocol::{
    ContextCategory, ContextReport, ContextRow, Event, JobId, JobInfo, JobOrigin, JobState, Op, TextKind,
};
use tokio::sync::mpsc;

use super::h43::H43;
use super::{key, plain_key, row, started_with, text};
use crate::tui::input;

fn full_screen() -> H43 {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started_with(Some("acme/tiny"), None));
    h
}

#[tokio::test(flavor = "current_thread")]
async fn a_paste_with_key_releases_is_typed_once() {
    let (tx, mut keys) = mpsc::unbounded_channel::<CtEvent>();
    for c in "abcdefgh".chars() {
        for kind in [KeyEventKind::Press, KeyEventKind::Release] {
            tx.send(CtEvent::Key(KeyEvent::new_with_kind(KeyCode::Char(c), KeyModifiers::NONE, kind))).unwrap();
        }
    }
    drop(tx);
    let mut ahead = input::Ahead::default();
    let mut got = String::new();
    while let Some(event) = input::next(&mut keys, &mut ahead).await {
        match event {
            CtEvent::Paste(piece) => got.push_str(&piece),
            CtEvent::Key(k) => {
                assert_ne!(k.kind, KeyEventKind::Release, "a release is dropped");
                if let KeyCode::Char(c) = k.code {
                    got.push(c);
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(got, "abcdefgh");
}

/// Every event `next` gives for `sent`, all of it already waiting.
async fn read_all(sent: &[CtEvent]) -> Vec<CtEvent> {
    let (tx, mut keys) = mpsc::unbounded_channel::<CtEvent>();
    for event in sent {
        tx.send(event.clone()).unwrap();
    }
    drop(tx);
    let mut ahead = input::Ahead::default();
    let mut got = Vec::new();
    while let Some(event) = input::next(&mut keys, &mut ahead).await {
        got.push(event);
    }
    got
}

fn alt_gr(c: char) -> CtEvent {
    CtEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT))
}

#[tokio::test(flavor = "current_thread")]
async fn a_paste_with_tabs_and_alt_gr_characters_is_one_paste() {
    let pasted = "fn a() {\n\tlet x = [1];\n}\n";
    let sent: Vec<CtEvent> = pasted
        .chars()
        .map(|c| match c {
            '\n' => CtEvent::Key(key(KeyCode::Enter)),
            '\t' => CtEvent::Key(key(KeyCode::Tab)),
            '{' | '}' | '[' | ']' => alt_gr(c),
            c => CtEvent::Key(key(KeyCode::Char(c))),
        })
        .collect();
    assert_eq!(read_all(&sent).await, [CtEvent::Paste(pasted.to_owned())]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_single_tab_alt_gr_or_control_key_stays_the_same_key() {
    let control = CtEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    for event in [CtEvent::Key(key(KeyCode::Tab)), alt_gr('@'), control] {
        assert_eq!(read_all(std::slice::from_ref(&event)).await, [event]);
    }
}

#[test]
fn a_chip_survives_the_history() {
    let long = format!("{}end", "line\n".repeat(20));
    let mut h = full_screen();
    h.key(key(KeyCode::Char('a')));
    h.key(key(KeyCode::Enter));
    h.state.paste(&mut h.app, &long, Size::new(80, 24), Instant::now());
    h.key(key(KeyCode::Up));
    h.key(key(KeyCode::Char('x')));
    h.key(key(KeyCode::Down));
    let ops = h.key(key(KeyCode::Enter));
    assert!(matches!(&ops[..], [Op::UserPrompt { text, .. }] if *text == long), "{ops:?}");
}

fn small_window(h: &mut H43) {
    h.event(&Event::ContextReport {
        report: ContextReport {
            model: "acme/tiny".into(),
            window: 1_000,
            used: 100,
            rows: vec![ContextRow { category: ContextCategory::System, tokens: 100, note: None }],
            cached_prefix: 0,
            prefix: 100,
            compact_at: 0.8,
        },
    });
}

fn sends_a_long_message(h: &mut H43) -> bool {
    h.state.paste(&mut h.app, &"word ".repeat(3_000), Size::new(80, 24), Instant::now());
    h.key(key(KeyCode::Enter)).iter().any(|op| matches!(op, Op::UserPrompt { .. }))
}

#[test]
fn a_new_session_forgets_the_window() {
    let mut h = full_screen();
    small_window(&mut h);
    h.event(&started_with(Some("acme/big"), None));
    assert!(sends_a_long_message(&mut h));
}

fn pick_in_scope_menu(h: &mut H43) {
    h.event(&Event::Menu {
        menu: "models.scope".into(),
        title: "Save the Main model: where".into(),
        columns: Vec::new(),
        rows: vec![row("project", &["project"])],
        keys: vec![plain_key("enter", "choose")],
        footer: None,
        selected: Some("project".into()),
        search: None,
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    });
    let ops = h.key(key(KeyCode::Enter));
    assert!(matches!(&ops[..], [Op::MenuAction { .. }]), "{ops:?}");
    h.event(&Event::MenuClosed { menu: "models.scope".into() });
}

#[test]
fn a_picked_model_forgets_the_window() {
    let mut h = full_screen();
    small_window(&mut h);
    pick_in_scope_menu(&mut h);
    h.event(&text(TextKind::Finding, "Set Main model to acme/big (saved to project)", true));
    assert!(sends_a_long_message(&mut h));
}

#[test]
fn a_refused_pick_keeps_the_window() {
    let mut h = full_screen();
    small_window(&mut h);
    pick_in_scope_menu(&mut h);
    h.event(&Event::Error { message: "cannot write the file".into() });
    assert!(!sends_a_long_message(&mut h));
}

#[test]
fn exit_is_not_quit() {
    let mut h = full_screen();
    h.event(&Event::Job {
        job: JobInfo {
            id: JobId(1),
            origin: JobOrigin::User,
            command: "npm run dev".into(),
            masked: false,
            background: true,
            state: JobState::Running,
            started_ms: 1_000,
            ended_ms: None,
        },
    });
    for c in "/exit".chars() {
        h.key(key(KeyCode::Char(c)));
    }
    h.key(key(KeyCode::Enter));
    assert!(h.app.question().is_none(), "no quit question");
}
