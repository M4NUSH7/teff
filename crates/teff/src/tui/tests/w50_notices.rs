//! The one-line notices of the full screen: on the first screen, and the answer to a save whose menu has closed.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{Event, MenuTab, PermissionMode, TextKind};

use super::h43::{H43, WIDTHS};
use super::{plain_key, row, started};

const QUIT: &str = "press ctrl+c again to quit";

fn opened(width: u16, rows: u16) -> H43 {
    let mut screen = H43::new(width, rows);
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    screen.draw();
    screen
}

fn at(screen: &H43, text: &str) -> Option<usize> {
    screen.rows().iter().position(|r| r.contains(text))
}

fn menu() -> Event {
    Event::Menu {
        menu: "settings".into(),
        title: "Settings".into(),
        columns: vec!["what".into()],
        rows: vec![row("a", &["line"])],
        keys: vec![plain_key("enter", "open")],
        selected: None,
        footer: None,
        search: None,
        empty: None,
        tabs: Vec::<MenuTab>::new(),
        tab: 0,
    }
}

#[test]
fn the_first_screen_shows_the_quit_notice_under_the_foot() {
    for (width, rows) in WIDTHS {
        let mut screen = opened(width, rows);
        let foot = at(&screen, "/ commands").expect("the foot row");
        screen.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        screen.draw();
        // the notice takes the place of the foot row while it shows
        assert_eq!(at(&screen, QUIT), Some(foot), "{width}x{rows}: {:?}", screen.rows());
        assert_eq!(at(&screen, "/ commands"), None, "{width}x{rows}: one row, one thing");
    }
}

#[test]
fn the_first_screen_says_why_an_image_was_not_attached() {
    let mut screen = opened(120, 40);
    let foot = at(&screen, "/ commands").expect("the foot row");
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake.png");
    std::fs::write(&fake, "not an image").unwrap();
    screen.app.on_paste(&fake.display().to_string());
    screen.draw();
    let row = screen.rows()[foot].trim().to_owned();
    assert!(!row.is_empty() && !row.contains("/ commands"), "the notice stands in the foot row: {:?}", screen.rows());
}

#[test]
fn the_answer_to_a_save_is_seen_after_its_menu_has_closed() {
    let mut screen = opened(120, 40);
    screen.event(&menu());
    screen.event(&Event::Text { kind: TextKind::Finding, text: "saved effort".into(), done: true });
    screen.event(&Event::MenuClosed { menu: "settings".into() });
    screen.draw();
    assert!(at(&screen, "saved effort").is_some(), "{:?}", screen.rows());
}
