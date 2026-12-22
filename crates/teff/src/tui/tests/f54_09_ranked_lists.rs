//! Frozen tests of unit 54-09: ranked lists, one esc, the rename editor and the keys of `/skills` and `/agents`.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{AgentId, CommandInfo, Event, FrontEnd, MenuSearch, Op, PermissionMode, Role};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, test_home, text_reply};
use tempfile::TempDir;

use super::h43::H43;
use super::{app, key, plain_key, row, started};
use crate::tui::select::{self, SelectState};

/// How long the engine is silent before its answer is taken as whole.
const QUIET: Duration = Duration::from_millis(400);
/// The longest an expected event is waited for.
const LIMIT: Duration = Duration::from_secs(10);

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn a_menu(event: &Event) -> bool {
    matches!(event, Event::Menu { .. })
}

/// A full screen of 120x36 over a real engine session in a temporary home.
struct Live {
    h: H43,
    front: FrontEnd,
    _handle: SessionHandle,
    _dir: TempDir,
}

impl Live {
    async fn start(skill: Option<&str>) -> Live {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        if let Some(name) = skill {
            let folder = test_home(&root).join("skills").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let text = format!("---\nname: {name}\ndescription: Tidy the tree\n---\nTidy it.\n");
            std::fs::write(folder.join("SKILL.md"), text).unwrap();
        }
        let script = ScriptedProvider::new(vec![text_reply("hi")]);
        let (front, handle) = engine_with(&root, script, Approvals::Interactive, |_| {});
        let mut h = H43::new(120, 36);
        h.app.full = true;
        let mut live = Live { h, front, _handle: handle, _dir: dir };
        live.until(|e| matches!(e, Event::CommandList { .. })).await;
        live.send(vec![Op::Screens { on: true }]).await;
        live.quiet().await;
        live
    }

    async fn quiet(&mut self) -> Vec<Event> {
        let mut seen = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout(QUIET, self.front.events.recv()).await {
            self.h.event(&ev);
            seen.push(ev);
        }
        seen
    }

    /// Feeds events to the screen until one is `done` (or the limit passes), then until quiet.
    async fn until(&mut self, done: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut seen = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout(LIMIT, self.front.events.recv()).await {
            self.h.event(&ev);
            let stop = done(&ev);
            seen.push(ev);
            if stop {
                break;
            }
        }
        seen.extend(self.quiet().await);
        seen
    }

    async fn send(&mut self, ops: Vec<Op>) {
        for op in ops {
            self.front.ops.send(op).await.unwrap();
        }
    }

    fn typed(&mut self, words: &str) -> Vec<Op> {
        words.chars().flat_map(|c| self.h.key(key(KeyCode::Char(c)))).collect()
    }

    /// Types a command line and enter, then waits for the event that answers it.
    async fn command(&mut self, words: &str, done: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut ops = self.typed(words);
        ops.extend(self.h.key(key(KeyCode::Enter)));
        self.send(ops).await;
        self.until(done).await
    }

    /// Puts the cursor on the row `id` of the open menu.
    fn choose(&mut self, id: &str) {
        let menu = self.h.app.menu.as_mut().expect("an open menu");
        let at = menu.rows.iter().position(|r| r.key == id);
        menu.selected = at.unwrap_or_else(|| panic!("no row {id}: {:?}", menu.rows));
    }

    fn screen(&mut self) -> Vec<String> {
        self.h.draw();
        self.h.rows()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_and_commands_rank() {
    let mut l = Live::start(None).await;
    for (command, query, best) in [("/help commands", "context", "/context"), ("/settings", "compact", "Compact")] {
        l.h.app.menu = None;
        l.h.app.select = SelectState::default();
        l.command(command, a_menu).await;
        assert!(l.h.app.menu.is_some(), "{command} opens a list");
        for c in query.chars() {
            let ops = l.typed(&c.to_string());
            if !ops.is_empty() {
                l.send(ops).await;
                l.quiet().await;
            }
        }
        let menu = l.h.app.menu.as_ref().expect("the list stays open");
        let shown = select::shown(menu, &l.h.app.select);
        let first = shown.first().map(|i| menu.rows[*i].cells[0].trim().to_owned()).unwrap_or_default();
        assert!(first.starts_with(best), "{command}: `{query}` puts {best:?} first, not {first:?}");
        assert!(menu.search.is_none(), "{command} declares no engine search: {:?}", menu.search);
    }
}

fn searched(query: &str) -> Event {
    Event::Menu {
        menu: "config".into(),
        title: "Settings".into(),
        columns: vec!["setting".into()],
        rows: vec![row("k00", &["judge"]), row("k01", &["memory"])],
        keys: vec![plain_key("enter", "change"), plain_key("esc", "close")],
        footer: None,
        selected: None,
        search: Some(MenuSearch { query: query.into(), hint: "type to search".into() }),
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    }
}

fn action(name: &str, input: Option<&str>) -> Op {
    Op::MenuAction { menu: "config".into(), row: Some("k00".into()), key: name.into(), input: input.map(str::to_owned) }
}

#[test]
fn one_esc_closes() {
    // a menu with a search of its own: with text typed, with none, and opened with a query
    for (opened, typed) in [("", "ju"), ("", ""), ("judge", "")] {
        let mut a = app();
        a.on_event(&searched(opened));
        for c in typed.chars() {
            a.on_key(key(KeyCode::Char(c)), Instant::now());
        }
        let ops = a.on_key(key(KeyCode::Esc), Instant::now()).ops;
        assert_eq!(ops, [action("esc", None)], "{opened:?} {typed:?}: the first esc is sent");
        assert!(a.menu.is_none(), "{opened:?} {typed:?}: the first esc closes");
    }

    let mut a = app();
    a.on_event(&searched("judge"));
    let ops = a.on_key(ctrl('u'), Instant::now()).ops;
    assert_eq!(ops, [action("search", Some(""))], "ctrl+u clears the text");
    assert!(a.menu.is_some(), "and keeps the menu");
}

fn named(name: &'static str) -> impl Fn(&Event) -> bool {
    move |e| matches!(e, Event::StatusNote { key, text } if key == "session.name" && text == name)
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_is_an_editor() {
    let mut l = Live::start(None).await;
    l.send(vec![Op::UserPrompt { images: Vec::new(), text: "hello".into() }]).await;
    l.until(|e| matches!(e, Event::TurnEnded { .. })).await;
    l.send(vec![Op::SlashCommand { name: "rename".into(), args: "alpha".into() }]).await;
    l.until(named("alpha")).await;

    l.command("/rename", a_menu).await;
    let rows = l.screen();
    assert!(!rows.iter().any(|r| r.contains("type to search")), "a box that asks for a name is no search: {rows:#?}");
    assert!(rows.iter().any(|r| r.contains("enter saves, esc leaves")), "the hint: {rows:#?}");
    assert!(rows.iter().filter(|r| r.contains("alpha")).count() >= 2, "the placeholder is the name: {rows:#?}");

    let ops = l.typed("beta");
    l.send(ops).await;
    let rows = l.screen();
    assert!(!rows.iter().any(|r| r.contains("No match")), "{rows:#?}");
    let ops = l.h.key(key(KeyCode::Enter));
    l.send(ops).await;
    let seen = l.until(named("beta")).await;
    assert!(seen.iter().any(named("beta")), "one enter saves: {seen:?}");
}

fn hidden(events: &[Event], skill: &str) -> bool {
    events.iter().any(|e| {
        matches!(e, Event::Menu { menu, rows, .. } if menu == "skills"
            && rows.iter().any(|r| r.key == skill && r.cells.get(3).map(String::as_str) == Some("no")))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn skills_enter_uses() {
    const SKILL: &str = "tidy-up";
    let skills = |e: &Event| matches!(e, Event::Menu { menu, .. } if menu == "skills");
    let mut l = Live::start(Some(SKILL)).await;
    l.command("/skills", skills).await;
    l.choose(SKILL);
    let keys: Vec<(String, String)> =
        l.h.app.menu.as_ref().expect("the list").keys.iter().map(|k| (k.key.clone(), k.label.clone())).collect();
    let key_row = l.screen();

    let ops = l.h.key(key(KeyCode::Enter));
    l.send(ops).await;
    let seen = l.until(|e| matches!(e, Event::PromptDraft { .. } | Event::Menu { .. })).await;
    assert!(!hidden(&seen, SKILL), "enter on a skill hid it: {seen:?}");
    assert_eq!(l.h.app.input.text(), format!("/{SKILL} "), "the prompt holds the skill");
    assert!(l.h.app.menu.is_none(), "the list closes");
    for want in [("enter", "use"), ("x", "show/hide")] {
        assert!(keys.iter().any(|(k, label)| (k.as_str(), label.as_str()) == want), "{want:?} in {keys:?}");
    }
    assert!(key_row.iter().any(|r| r.contains("use enter")), "the key row says `use enter`: {key_row:#?}");

    l.h.app.input.clear();
    l.command("/skills", skills).await;
    l.choose(SKILL);
    let ops = l.h.key(ctrl('x'));
    l.send(ops).await;
    let seen = l.until(skills).await;
    assert!(hidden(&seen, SKILL), "x hides the skill: {seen:?}");
}

#[test]
fn agents_keys_stay_in_the_list() {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.event(&Event::CommandList { commands: vec![CommandInfo::new("agents", "Running agents and replies")] });
    for id in ["explore-1", "explore-2"] {
        h.event(&Event::SubagentStarted { agent: AgentId::from(id), role: Role::Worker, task: None, session: None });
    }
    let mut ops = Vec::new();
    for c in "/agents".chars() {
        ops.extend(h.key(key(KeyCode::Char(c))));
    }
    ops.extend(h.key(key(KeyCode::Enter)));
    assert!(h.state.activity.open && ops.is_empty(), "the list is open: {ops:?}");

    for code in [KeyCode::Up, KeyCode::Up] {
        h.key(key(code));
        assert!(h.state.activity.open, "up at the first row keeps the list");
        assert_eq!(h.state.activity.cursor, 0);
    }
    for _ in 0..4 {
        h.key(key(KeyCode::Down));
    }
    assert_eq!(h.state.activity.cursor, 1, "down stops at the last row");

    // nothing typed or erased while the list is open reaches the prompt
    h.app.input.insert_str("draft");
    for code in [KeyCode::Char('q'), KeyCode::Backspace, KeyCode::Delete, KeyCode::Home] {
        h.key(key(code));
    }
    assert!(h.state.activity.open, "the list closes only by esc or enter");
    assert_eq!(h.app.input.text(), "draft", "a key reached the prompt");
    h.key(key(KeyCode::Esc));
    assert!(!h.state.activity.open, "esc closes it");
}
