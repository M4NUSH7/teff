//! A menu with tabs: each tab opens again on the row it was left on.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{Event, MenuTab};

use super::{app, plain_key, row};
use crate::tui::app::App;
use crate::tui::select;

/// A menu event of three rows; `same_id` gives both tabs one menu id, as the settings screen does.
fn opened(tab: usize, same_id: bool, selected: Option<&str>) -> Event {
    let names = ["Waves", "Git"];
    Event::Menu {
        menu: if same_id { "settings".into() } else { format!("screen-{tab}") },
        title: "Work".into(),
        columns: vec!["what".into()],
        rows: (0..3).map(|i| row(&format!("{tab}:{i}"), &[&format!("line {i}")])).collect(),
        keys: vec![plain_key("enter", "open")],
        selected: selected.map(str::to_owned),
        footer: None,
        search: None,
        empty: None,
        tabs: names.iter().map(|n| MenuTab { label: (*n).into(), run: format!("work {n}") }).collect(),
        tab,
    }
}

fn leave_by_tab(app: &mut App) {
    let menu = app.menu.as_mut().expect("a menu is open");
    select::on_key(&mut app.select, menu, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
}

fn selected_key(app: &App) -> Option<String> {
    app.menu.as_ref().and_then(|m| m.selected_row()).map(|r| r.key.clone())
}

#[test]
fn a_tab_opens_again_on_the_row_it_was_left_on() {
    for same_id in [false, true] {
        let mut app = app();
        app.on_event(&opened(0, same_id, None));
        app.menu.as_mut().expect("a menu is open").selected = 2;
        leave_by_tab(&mut app);
        app.on_event(&opened(1, same_id, None));
        assert_eq!(selected_key(&app).as_deref(), Some("1:0"), "a tab opened for the first time starts at its top");
        leave_by_tab(&mut app);
        app.on_event(&opened(0, same_id, None));
        assert_eq!(selected_key(&app).as_deref(), Some("0:2"), "same id: {same_id}");
    }
}

#[test]
fn a_row_the_engine_names_wins() {
    let mut app = app();
    app.on_event(&opened(0, false, None));
    app.menu.as_mut().expect("a menu is open").selected = 2;
    leave_by_tab(&mut app);
    app.on_event(&opened(1, false, None));
    leave_by_tab(&mut app);
    app.on_event(&opened(0, false, Some("0:1")));
    assert_eq!(selected_key(&app).as_deref(), Some("0:1"));
}
