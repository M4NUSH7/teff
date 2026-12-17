//! Tests of the full-frame screen's review fixes: palette keys, pastes, resume order and an undecodable user row.

use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Size;
use teff_core::protocol::{CommandInfo, PermissionMode, channel};
use teff_store::Db;
use teff_store::rows::{self, Message, Session};
use tokio::sync::mpsc;

use super::h43::H43;
use super::vt::info;
use super::{key, started};
use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::Block;
use crate::tui::cmdpalette::{self, PaletteKey, PaletteState};
use crate::tui::dialog::Dialog;
use crate::tui::full::drive_full;
use crate::tui::replay;
use crate::tui::welcome::Welcome;

fn replayed(text: &str) -> Vec<Block> {
    vec![Block::Lines(vec![Line::new(LineKind::Status, vec![Span::plain(text)])])]
}

fn commands() -> Vec<CommandInfo> {
    vec![CommandInfo::new("help", "Show the commands"), CommandInfo::new("model", "Choose the model")]
}

#[test]
fn a_chord_is_not_typed_into_the_palette_and_altgr_is() {
    let mut p = PaletteState::new(&commands());
    for (c, modifiers) in [('p', KeyModifiers::CONTROL), ('c', KeyModifiers::CONTROL), ('u', KeyModifiers::CONTROL), ('x', KeyModifiers::ALT)] {
        assert_eq!(p.on_key(KeyEvent::new(KeyCode::Char(c), modifiers)), PaletteKey::Stay, "{c}");
        assert_eq!(p.query, "", "{c} with {modifiers:?} was typed");
    }
    p.on_key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT));
    assert_eq!(p.query, "@", "AltGr types its character");
}

#[test]
fn backspace_resets_the_selection() {
    let mut p = PaletteState::new(&commands());
    p.on_key(key(KeyCode::Char('o')));
    p.on_key(key(KeyCode::Down));
    assert_eq!(p.selected, 1);
    p.on_key(key(KeyCode::Backspace));
    assert_eq!(p.query, "");
    assert_eq!(p.selected, 0);
}

#[test]
fn a_paste_goes_to_the_open_query_and_not_to_the_prompt() {
    let mut h = H43::new(80, 24);
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    let size = Size::new(80, 24);

    h.state.dialogs.push(cmdpalette::open(&commands()));
    h.state.paste(&mut h.app, "mo\r\nd", size, Instant::now());
    match h.state.dialogs.top() {
        Some(Dialog::Palette(p)) => assert_eq!(p.query, "mod", "the palette query holds the paste"),
        other => panic!("the palette is not on top: {other:?}"),
    }
    assert!(h.app.input.is_empty(), "nothing reached the prompt under the palette");
    h.key(key(KeyCode::Esc));

    h.state.find.open();
    h.state.paste(&mut h.app, "to\tken\n", size, Instant::now());
    assert_eq!(h.state.find.query, "token", "the find query holds the paste");
    assert!(h.app.input.is_empty(), "nothing reached the prompt under find");
    h.key(key(KeyCode::Esc));

    h.state.copy.open(0);
    h.state.paste(&mut h.app, "dropped", size, Instant::now());
    assert!(h.app.input.is_empty(), "nothing reached the prompt under copy mode");
    h.key(key(KeyCode::Esc));

    h.state.paste(&mut h.app, "kept", size, Instant::now());
    assert_eq!(h.app.input.text(), "kept", "with nothing open the prompt takes the paste");
}

#[tokio::test(flavor = "current_thread")]
async fn the_initial_prompt_follows_the_replayed_history() {
    let (front, engine) = channel(16);
    let (_keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut h = H43::new(80, 50);
    let mut shell = info();
    shell.initial_prompt = Some("the newest ask".into());
    let welcome = Welcome { version: "9.8.7".into(), model: None, effort: None, cwd: "/work/shop-api".into(), git: None };
    engine.events.send(started("shop-api", Some("main"), PermissionMode::Manual)).await.unwrap();
    // the events close while the ops stay open, so the prompt is sent and the loop draws once more
    drop(engine.events);
    let drive = drive_full(&mut h.screen, front, shell, keys, Some(welcome), replayed("replayed history"));
    tokio::time::timeout(Duration::from_secs(10), drive).await.expect("the loop ended").unwrap();
    let rows = h.rows();
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle:?} is not in {rows:?}"));
    assert!(!rows.iter().any(|r| r.contains("9.8.7")), "the full screen draws no welcome box: {rows:?}");
    assert!(at("replayed history") < at("the newest ask"), "the prompt comes after the history: {rows:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn the_replay_is_kept_when_the_loop_ends_before_the_session_starts() {
    let (front, engine) = channel(16);
    let (_keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut h = H43::new(80, 24);
    drop(engine);
    let drive = drive_full(&mut h.screen, front, info(), keys, None, replayed("replayed history"));
    tokio::time::timeout(Duration::from_secs(10), drive).await.expect("the loop ended").unwrap();
    let rows = h.rows();
    assert!(rows.iter().any(|r| r.contains("replayed history")), "{rows:?}");
}

#[test]
fn an_undecodable_user_row_is_shown_from_its_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let db = Db::open(&path).unwrap();
    db.write(|tx| {
        rows::insert_session(
            tx,
            &Session {
                id: "s1".into(),
                parent_id: None,
                role: "orchestrator".into(),
                agent_name: None,
                provider: None,
                model: None,
                title: None,
                mode: "manual".into(),
                output_style: "efficient".into(),
                created_at: 1000,
                updated_at: 1000,
                ended_at: None,
                handoff_from: None,
                handoff_doc: None,
            },
        )?;
        rows::insert_message(
            tx,
            &Message {
                id: "m1".into(),
                session_id: "s1".into(),
                turn: 1,
                seq: 1,
                role: "user".into(),
                content: Some("add tokens".into()),
                blocks: Some("{this is not json".into()),
                tokens: None,
                created_at: 1001,
            },
        )
    })
    .unwrap();
    drop(db);
    let blocks = replay::load(&path, "s1", dir.path()).unwrap();
    let text: Vec<String> = blocks
        .iter()
        .flat_map(|block| match block {
            Block::Lines(lines) => lines.iter().map(Line::text).collect::<Vec<_>>(),
            Block::User { text, .. } => vec![text.clone()],
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(text, ["add tokens", ""]);
}
