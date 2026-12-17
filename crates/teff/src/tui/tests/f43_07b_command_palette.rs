//! Frozen tests of the command palette: its items, filtering, keys, window and rows.

use crossterm::event::KeyCode;
use ratatui::style::Modifier;
use ratatui::text::Line as RLine;
use teff_core::protocol::{CommandInfo, CommandKind};
use unicode_width::UnicodeWidthStr;

use super::key;
use crate::tui::block::Action;
use crate::tui::cmdpalette::{Item, PaletteKey, PaletteState};

/// The seven screen actions, in the order the palette lists them.
fn actions() -> [(&'static str, &'static str, Action); 7] {
    [
        ("Find in transcript", "ctrl+f", Action::Find),
        ("Copy mode", "ctrl+y", Action::CopyMode),
        ("Scroll to top", "ctrl+home", Action::Top),
        ("Scroll to bottom", "ctrl+end", Action::Bottom),
        ("Cycle mode", "shift+tab", Action::Mode),
        ("Open a terminal", "", Action::Terminal),
        ("Activity", "ctrl+t", Action::Activity),
    ]
}

/// Twelve primary commands; only `model` has an `m`, so the query `mod` matches 3 of the 19 items.
fn primaries() -> Vec<CommandInfo> {
    [
        ("model", "Choose the model"),
        ("help", "Show the commands"),
        ("new", "Start a new session"),
        ("diff", "Show the diff"),
        ("undo", "Undo the last change"),
        ("redo", "Redo the last change"),
        ("plan", "Show the plan"),
        ("stats", "Show the usage"),
        ("run", "Run a command"),
        ("init", "Set up the project"),
        ("clear", "Clear the screen"),
        ("exit", "Leave the session"),
    ]
    .iter()
    .map(|(name, summary)| CommandInfo::new(name, summary))
    .collect()
}

/// Rows the palette never lists as items, or lists only after three characters.
fn extras() -> Vec<CommandInfo> {
    vec![
        CommandInfo { kind: CommandKind::Child, parent: Some("model".into()), ..CommandInfo::new("set", "Set the model") },
        CommandInfo { hidden: true, canonical: Some("model".into()), ..CommandInfo::new("oldname", "Old alias") },
        CommandInfo { kind: CommandKind::Skill, ..CommandInfo::new("abcskill", "A skill") },
        CommandInfo { kind: CommandKind::Setting, ..CommandInfo::new("xyzsetting", "A setting") },
    ]
}

fn everything() -> Vec<CommandInfo> {
    let mut all = primaries();
    all.extend(extras());
    all
}

fn typed(p: &mut PaletteState, text: &str) {
    for c in text.chars() {
        p.on_key(key(KeyCode::Char(c)));
    }
}

fn shown(p: &PaletteState) -> Vec<&Item> {
    p.shown.iter().map(|i| &p.rows[*i]).collect()
}

fn labels(p: &PaletteState) -> Vec<String> {
    shown(p).iter().map(|item| item.label.clone()).collect()
}

fn slash(name: &str) -> Action {
    Action::Slash(name.to_owned())
}

fn runs(p: &PaletteState, name: &str) -> bool {
    shown(p).iter().any(|item| item.action == slash(name))
}

fn text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn reversed(row: &RLine<'static>) -> bool {
    row.style.add_modifier.contains(Modifier::REVERSED) || row.spans.iter().any(|s| s.style.add_modifier.contains(Modifier::REVERSED))
}

/// 7 screen actions and 43 commands: 50 items.
fn fifty() -> Vec<CommandInfo> {
    (0..43).map(|i| CommandInfo::new(&format!("cmd{i:02}"), &format!("Summary {i}"))).collect()
}

#[test]
fn empty_query_lists_actions_then_primaries() {
    let p = PaletteState::new(&everything());
    let items = shown(&p);
    assert_eq!(items.len(), 12 + 7, "12 primaries and 7 actions");
    for (item, command) in items[..12].iter().zip(primaries()) {
        assert_eq!(item.label, format!("/{}", command.name));
        assert_eq!(item.hint, command.summary, "{}", command.name);
        assert_eq!(item.action, slash(&command.name));
    }
    for (item, (label, hint, action)) in items[12..].iter().zip(actions()) {
        assert_eq!(item.label, label);
        assert_eq!(item.hint, hint, "{label}");
        assert_eq!(item.action, action, "{label}");
    }
}

#[test]
fn child_and_hidden_commands_are_not_items() {
    let p = PaletteState::new(&everything());
    for name in ["set", "oldname"] {
        assert!(!p.rows.iter().any(|item| item.action == slash(name)), "{name} is not an item");
    }
    assert_eq!(p.rows.len(), 7 + 12 + 2, "the actions, the primaries, one skill and one setting");
}

#[test]
fn skills_and_settings_need_three_characters() {
    let mut p = PaletteState::new(&everything());
    typed(&mut p, "ab");
    assert!(!runs(&p, "abcskill"), "two characters do not show a skill");
    typed(&mut p, "c");
    assert!(runs(&p, "abcskill"), "three characters show it");
    let mut q = PaletteState::new(&everything());
    typed(&mut q, "xy");
    assert!(!runs(&q, "xyzsetting"), "two characters do not show a setting");
    typed(&mut q, "z");
    assert!(runs(&q, "xyzsetting"), "three characters show it");
}

#[test]
fn word_prefix_filtering() {
    let mut p = PaletteState::new(&primaries());
    typed(&mut p, "scr bo");
    assert_eq!(labels(&p), ["Scroll to bottom"]);
    let mut upper = PaletteState::new(&primaries());
    typed(&mut upper, "SCR BO");
    assert_eq!(labels(&upper), ["Scroll to bottom"], "case does not matter");
    let mut none = PaletteState::new(&primaries());
    typed(&mut none, "zzz");
    assert!(none.shown.is_empty(), "{:?}", labels(&none));
    assert_eq!(none.query, "zzz");
}

#[test]
fn subsequence_filtering() {
    let mut p = PaletteState::new(&primaries());
    typed(&mut p, "fnd");
    assert!(labels(&p).iter().any(|l| l == "Find in transcript"), "{:?}", labels(&p));
}

#[test]
fn enter_runs_the_selected_action() {
    let mut p = PaletteState::new(&primaries());
    p.on_key(key(KeyCode::Down));
    p.on_key(key(KeyCode::Down));
    assert_eq!(p.selected, 2);
    assert_eq!(p.clone().on_key(key(KeyCode::Enter)), PaletteKey::Run(slash("new")), "the third command");
    // the actions stand after the twelve commands
    for _ in 0..12 {
        p.on_key(key(KeyCode::Down));
    }
    assert_eq!(p.selected, 14);
    assert_eq!(p.on_key(key(KeyCode::Enter)), PaletteKey::Run(Action::Top));
}

#[test]
fn enter_with_no_match_closes() {
    let mut p = PaletteState::new(&primaries());
    typed(&mut p, "zzz");
    assert_eq!(p.query, "zzz");
    assert!(p.shown.is_empty());
    assert_eq!(p.on_key(key(KeyCode::Enter)), PaletteKey::Close);
}

#[test]
fn esc_closes_and_other_keys_stay() {
    let mut p = PaletteState::new(&primaries());
    assert_eq!(p.on_key(key(KeyCode::Tab)), PaletteKey::Stay);
    assert_eq!(p.on_key(key(KeyCode::Left)), PaletteKey::Stay);
    assert!(p.query.is_empty() && p.selected == 0, "a key that stays changes nothing");
    assert!(!p.rows.is_empty(), "the palette has items");
    assert_eq!(p.on_key(key(KeyCode::Esc)), PaletteKey::Close);
}

#[test]
fn selection_is_clamped_and_windowed() {
    let mut p = PaletteState::new(&fifty());
    assert_eq!(p.shown.len(), 50);
    for _ in 0..30 {
        p.on_key(key(KeyCode::Down));
    }
    assert_eq!(p.selected, 30);
    let rows = p.rows(60, 10);
    assert_eq!(rows.len(), 10, "the query row, 8 item rows and the footer");
    let label = p.rows[p.shown[p.selected]].label.clone();
    let inner = &rows[1..rows.len() - 1];
    let at = inner.iter().position(|r| text(r).contains(&label)).unwrap_or_else(|| panic!("{label} is not in the window"));
    assert!(reversed(&inner[at]), "the selected row is reversed");
    assert_eq!(inner.iter().filter(|r| reversed(r)).count(), 1, "only the selected row is reversed");
    for _ in 0..100 {
        p.on_key(key(KeyCode::Down));
    }
    assert_eq!(p.selected, 49, "Down stops at the last item");
    for _ in 0..200 {
        p.on_key(key(KeyCode::Up));
    }
    assert_eq!(p.selected, 0, "Up stops at the first item");
}

#[test]
fn rows_fit_the_width_at_four_widths() {
    let mut long = everything();
    long.push(CommandInfo::new("verbosecommandnamethatgoeson", &"a summary that is far too long to fit ".repeat(4)));
    for width in 40..=62u16 {
        let plain = PaletteState::new(&long);
        let mut filtered = PaletteState::new(&long);
        typed(&mut filtered, "mod");
        for (name, p) in [("all", &plain), ("mod", &filtered)] {
            let rows = p.rows(width, 20);
            assert!(!rows.is_empty(), "{name} at {width}: the palette draws");
            assert!(rows.len() <= 20, "{name} at {width}: at most the height");
            for row in &rows {
                let w = UnicodeWidthStr::width(text(row).as_str());
                assert!(w <= usize::from(width), "{name} at {width}: {:?} is {w} wide", text(row));
            }
        }
    }
}

#[test]
fn typing_resets_the_selection() {
    let mut p = PaletteState::new(&primaries());
    p.on_key(key(KeyCode::Down));
    assert_eq!(p.selected, 1);
    typed(&mut p, "a");
    assert_eq!(p.query, "a");
    assert_eq!(p.selected, 0);
}

#[test]
fn footer_counts_matches() {
    let mut p = PaletteState::new(&primaries());
    typed(&mut p, "mod");
    assert_eq!(p.shown.len(), 3, "{:?}", labels(&p));
    let rows = p.rows(60, 24);
    let last = rows.last().map(text).unwrap_or_default();
    assert_eq!(last.trim(), "3 of 19");
}
