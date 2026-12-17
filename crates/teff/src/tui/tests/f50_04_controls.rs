//! Frozen tests of the toggles and sliders of a menu row, the provider list and the `/` list (50-04).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::commands::Registry;
use teff_core::config::TeffHome;
use teff_core::protocol::{
    CommandInfo, CommandKind, Control, ControlKind, ControlStop, Event, FrontEnd, MenuRow, Op, RowMark,
};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, test_home};
use teff_provider::keys::{Secret, Stored};
use unicode_width::UnicodeWidthStr;

use crate::commands_bin::Provider;
use crate::provider_cmd::Keychain;
use crate::transcript::Style;
use crate::tui::complete::{self, Enter};
use crate::tui::controls::{self, ControlKey};
use crate::tui::palette;
use crate::tui::space;
use crate::tui::theme::Token;

// ---- controls ----

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn control(
    kind: ControlKind,
    list: &[(&str, &str)],
    current: Option<usize>,
    recommended: Option<usize>,
    typed: bool,
) -> Control {
    let mut stops = Vec::new();
    for (value, label) in list {
        stops.push(ControlStop { value: (*value).to_owned(), label: (*label).to_owned() });
    }
    Control { kind, stops, current, recommended, typed, key: "enter".into() }
}

fn on_off(current: Option<usize>) -> Control {
    control(ControlKind::Toggle, &[("true", "on"), ("false", "off")], current, None, false)
}

fn screen_toggle(current: Option<usize>) -> Control {
    control(ControlKind::Toggle, &[("full", "full"), ("inline", "inline")], current, None, false)
}

/// Four stops: low, medium, high, max.
fn four(current: Option<usize>, recommended: Option<usize>, typed: bool) -> Control {
    control(
        ControlKind::Slider,
        &[("low", "low"), ("medium", "medium"), ("high", "high"), ("max", "max")],
        current,
        recommended,
        typed,
    )
}

fn text_of(spans: &[RSpan<'static>]) -> String {
    spans.iter().map(|s| s.content.as_ref()).collect()
}

fn span_with<'a>(spans: &'a [RSpan<'static>], word: &str) -> &'a RSpan<'static> {
    spans
        .iter()
        .find(|s| s.content.trim() == word)
        .unwrap_or_else(|| panic!("no span holds {word:?}: {:?}", text_of(spans)))
}

fn dim() -> Option<ratatui::style::Color> {
    palette::style(Style::Dim).fg
}

fn inked<'a>(spans: &'a [RSpan<'static>]) -> Vec<&'a RSpan<'static>> {
    spans.iter().filter(|s| !s.content.trim().is_empty()).collect()
}

#[test]
fn boolean_toggle_draws_on_and_off() {
    let on = controls::spans(&on_off(Some(0)), Some(0), false, 40);
    assert_eq!(text_of(&on), "\u{2501}\u{2501}\u{25cf} on");
    assert!(!inked(&on).is_empty());
    assert!(inked(&on).iter().all(|s| s.style.fg == palette::style(Style::Ok).fg), "on is Ok: {on:?}");
    let off = controls::spans(&on_off(Some(1)), Some(1), false, 40);
    assert_eq!(text_of(&off), "\u{25cf}\u{2501}\u{2501} off");
    assert!(!inked(&off).is_empty());
    assert!(inked(&off).iter().all(|s| s.style.fg == dim()), "off is dim: {off:?}");
    let focused = controls::spans(&on_off(Some(0)), Some(0), true, 40);
    assert_eq!(text_of(&focused), "\u{2501}\u{2501}\u{25cf} on", "a toggle looks the same focused");
}

#[test]
fn word_toggle_shows_both_words() {
    let focused = controls::spans(&screen_toggle(Some(0)), Some(0), true, 40);
    assert_eq!(text_of(&focused), "full  inline");
    let full = span_with(&focused, "full");
    assert!(full.style.add_modifier.contains(Modifier::BOLD), "the current word is bold");
    assert_eq!(full.style.bg, palette::surface(Token::Select), "and on Select when focused");
    assert_eq!(span_with(&focused, "inline").style.fg, dim(), "the other word is dim");
    let plain = controls::spans(&screen_toggle(Some(0)), Some(0), false, 40);
    assert_eq!(text_of(&plain), "full  inline");
    let full = span_with(&plain, "full");
    assert!(full.style.add_modifier.contains(Modifier::BOLD), "bold alone when not focused");
    assert_eq!(full.style.bg, None);
    let second = controls::spans(&screen_toggle(Some(1)), Some(1), false, 40);
    assert!(span_with(&second, "inline").style.add_modifier.contains(Modifier::BOLD), "the current word follows the value");
    assert_eq!(span_with(&second, "full").style.fg, dim());
}

#[test]
fn slider_marks_current_and_recommended() {
    let c = four(Some(2), Some(1), false);
    let focused = controls::spans(&c, Some(2), true, 40);
    assert_eq!(text_of(&focused), "\u{2039} \u{25cb}\u{2501}\u{2501}\u{25c6}\u{2501}\u{2501}\u{25cf}\u{2501}\u{2501}\u{25cb} \u{203a}  high");
    let plain = controls::spans(&c, Some(2), false, 40);
    assert_eq!(text_of(&plain), "\u{25cb}\u{2501}\u{2501}\u{25c6}\u{2501}\u{2501}\u{25cf}\u{2501}\u{2501}\u{25cb}  high");
    let current = plain.iter().find(|s| s.content.contains('\u{25cf}')).expect("the current stop is drawn");
    assert_eq!(current.style.fg, palette::style(Style::Path).fg, "the current stop is Path");
    let others: Vec<&RSpan<'static>> = plain.iter().filter(|s| s.content.contains('\u{25cb}')).collect();
    assert!(!others.is_empty() && others.iter().all(|s| s.style.fg == dim()), "the other stops are dim: {plain:?}");
    let on_it = controls::spans(&four(Some(1), Some(1), false), Some(1), false, 40);
    assert_eq!(text_of(&on_it), "\u{25cb}\u{2501}\u{2501}\u{25cf}\u{2501}\u{2501}\u{25cb}\u{2501}\u{2501}\u{25cb}  medium", "no diamond on the current stop");
    let moved = controls::spans(&four(Some(2), Some(1), false), Some(3), false, 40);
    assert_eq!(text_of(&moved), "\u{25cb}\u{2501}\u{2501}\u{25c6}\u{2501}\u{2501}\u{25cb}\u{2501}\u{2501}\u{25cf}  max", "the moved stop is the marked one");
}

#[test]
fn custom_value_has_no_current_stop() {
    let c = four(None, None, true);
    let spans = controls::spans(&c, None, false, 40);
    assert_eq!(text_of(&spans), "\u{25cb}\u{2501}\u{2501}\u{25cb}\u{2501}\u{2501}\u{25cb}\u{2501}\u{2501}\u{25cb}  custom");
    assert!(!text_of(&spans).contains('\u{25cf}'), "no stop is the current one");
    let stops: Vec<&RSpan<'static>> = spans.iter().filter(|s| s.content.contains('\u{25cb}')).collect();
    assert!(!stops.is_empty() && stops.iter().all(|s| s.style.fg == dim()), "every stop is dim: {spans:?}");
}

#[test]
fn narrow_slider_is_the_label() {
    let spans = controls::spans(&four(Some(2), Some(1), false), Some(2), true, 12);
    assert_eq!(text_of(&spans), "\u{2039} high \u{203a}");
}

#[test]
fn toggle_saves_at_once() {
    let on = on_off(Some(0));
    let words = screen_toggle(Some(1));
    for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Left, KeyCode::Right] {
        assert_eq!(controls::on_key(&on, Some(0), key(code)), ControlKey::Save("false".into()), "{code:?} on a toggle that is on");
        assert_eq!(controls::on_key(&on_off(Some(1)), Some(1), key(code)), ControlKey::Save("true".into()), "{code:?} on a toggle that is off");
        assert_eq!(controls::on_key(&words, Some(1), key(code)), ControlKey::Save("full".into()), "{code:?} on a word toggle");
    }
    for code in [KeyCode::Char('x'), KeyCode::Tab, KeyCode::Up, KeyCode::Esc] {
        assert_eq!(controls::on_key(&on, Some(0), key(code)), ControlKey::Pass, "{code:?} is not a toggle key");
    }
}

#[test]
fn slider_moves_then_saves() {
    let c = four(Some(0), Some(1), false);
    assert_eq!(controls::on_key(&c, Some(0), key(KeyCode::Right)), ControlKey::Move(1));
    assert_eq!(controls::on_key(&c, Some(1), key(KeyCode::Right)), ControlKey::Move(2));
    assert_eq!(controls::on_key(&c, Some(2), key(KeyCode::Enter)), ControlKey::Save("high".into()), "Enter saves the moved stop");
    assert_eq!(controls::on_key(&c, Some(2), key(KeyCode::Left)), ControlKey::Move(1));
    assert_eq!(controls::on_key(&c, Some(0), key(KeyCode::Enter)), ControlKey::Pass, "Enter without a move does nothing");
    let typed = four(Some(0), Some(1), true);
    assert_eq!(controls::on_key(&typed, Some(0), key(KeyCode::Enter)), ControlKey::Type, "Enter on a typed control opens the editor");
    for code in [KeyCode::Char(' '), KeyCode::Char('x'), KeyCode::Tab, KeyCode::Up] {
        assert_eq!(controls::on_key(&c, Some(0), key(code)), ControlKey::Pass, "{code:?} is not a slider key");
    }
}

#[test]
fn slider_stops_at_the_ends() {
    let c = four(Some(3), Some(1), false);
    assert_eq!(controls::on_key(&c, Some(3), key(KeyCode::Right)), ControlKey::Move(3), "Right on the last stop stays on it");
    assert_eq!(controls::on_key(&c, Some(0), key(KeyCode::Left)), ControlKey::Move(0), "Left on the first stop stays on it");
    let custom = four(None, Some(1), true);
    assert_eq!(controls::on_key(&custom, None, key(KeyCode::Right)), ControlKey::Move(0), "from a custom value Right goes to the first stop");
    assert_eq!(controls::on_key(&custom, None, key(KeyCode::Left)), ControlKey::Move(3), "and Left to the last");
}

#[test]
fn esc_puts_an_unsaved_stop_back() {
    let c = four(Some(0), Some(1), false);
    assert_eq!(controls::on_key(&c, Some(2), key(KeyCode::Esc)), ControlKey::Back, "after a move");
    assert_eq!(controls::on_key(&c, Some(0), key(KeyCode::Esc)), ControlKey::Pass, "without one");
}

#[test]
fn note_names_the_recommended_stop() {
    let c = four(Some(0), Some(1), false);
    assert_eq!(controls::note(&c, Some(1)), "", "nothing on the recommended stop");
    assert_eq!(controls::note(&c, Some(2)), "recommended: medium");
    assert_eq!(controls::note(&c, Some(0)), "recommended: medium");
    assert_eq!(controls::note(&c, None), "recommended: medium", "a custom value is not on it either");
}

// ---- the provider list ----

/// A keychain in memory with one key per provider.
#[derive(Default)]
struct Vault {
    keys: Mutex<BTreeMap<String, String>>,
}

impl Vault {
    fn put(&self, provider: &str, key: &str) {
        self.keys.lock().unwrap().insert(provider.to_owned(), key.to_owned());
    }
}

impl Keychain for Vault {
    fn get(&self, provider: &str) -> Option<String> {
        self.keys.lock().unwrap().get(provider).cloned()
    }

    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        self.put(provider, key.expose());
        Ok(Stored::Keychain)
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        Ok(self.keys.lock().unwrap().remove(provider).is_some())
    }
}

async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(Duration::from_secs(60), front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let event = next(front).await;
        let done = stop(&event);
        out.push(event);
        if done {
            return out;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_rows_are_grouped_and_marked() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let home = TeffHome::at(test_home(&root));
    let vault = Arc::new(Vault::default());
    vault.put("openai", "sk-openai-fixture-1");
    vault.put("anthropic", "sk-anthropic-fixture-2");
    let (chain, launch) = (vault, root.clone());
    let (mut front, handle) = engine_with(&root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        let registry = b.get::<Registry>().expect("the registry");
        let env = Arc::new(|_name: &str| -> Option<String> { None });
        registry.register(Arc::new(Provider::new(home, launch, chain, env)));
    });
    until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    front.ops.send(Op::SlashCommand { name: "provider".into(), args: String::new() }).await.unwrap();
    let events = until(&mut front, |e| matches!(e, Event::Menu { menu, .. } if menu == "provider")).await;
    let rows: Vec<MenuRow> = events
        .iter()
        .find_map(|e| match e {
            Event::Menu { menu, rows, .. } if menu == "provider" => Some(rows.clone()),
            _ => None,
        })
        .expect("the provider menu");
    front.ops.send(Op::Shutdown).await.unwrap();
    until(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();

    let catalogue = teff_provider::catalogue::embedded();
    // a local provider counts as connected: it needs no key
    let connected = |id: &str| id == "openai" || id == "anthropic" || catalogue.providers.iter().any(|p| p.id == id && p.local);
    let mut want: Vec<String> = catalogue.providers.iter().filter(|p| connected(&p.id)).map(|p| p.id.clone()).collect();
    let up_front = want.len();
    want.extend(catalogue.providers.iter().filter(|p| !connected(&p.id)).map(|p| p.id.clone()));
    let got: Vec<String> = rows.iter().map(|r| r.cells[0].clone()).collect();
    assert_eq!(got, want, "the connected providers first, each part in catalogue order");
    for (i, row) in rows.iter().enumerate() {
        let name = &row.cells[0];
        let (group, mark) = if i < up_front { ("Connected", RowMark::On) } else { ("Available", RowMark::None) };
        assert_eq!(row.group.as_deref(), Some(group), "the group of {name}");
        assert_eq!(row.mark, mark, "the mark of {name}");
    }
    let hint_of = |id: &str| rows.iter().find(|r| r.cells[0] == id).and_then(|r| r.hint.clone());
    assert_eq!(hint_of("openai").as_deref(), Some("key ends re-1"));
    assert_eq!(hint_of("anthropic").as_deref(), Some("key ends re-2"));
    if let Some(local) = catalogue.providers.iter().find(|p| p.local) {
        assert_eq!(hint_of(&local.id).as_deref(), Some("no key needed"), "a local provider needs no key");
    }
    for row in &rows {
        for shown in row.cells.iter().chain(row.hint.iter()) {
            assert!(!shown.contains("fixture") && !shown.contains("sk-"), "only the last 4 characters of a key appear: {shown:?}");
        }
    }
}

// ---- the `/` list ----

const PRIMARIES: [(&str, &str); 16] = [
    ("new", "Start a fresh session"),
    ("resume", "Open an earlier session"),
    ("model", "Choose the models"),
    ("settings", "Change how teff works"),
    ("compact", "Shrink the context now"),
    ("providers", "Connect model providers"),
    ("agents", "Running agents and replies"),
    ("context", "What fills the context, and the cost"),
    ("permissions", "What teff may do without asking"),
    ("memory", "What teff remembers here"),
    ("skills", "Show and hide skills"),
    ("mcp", "MCP servers and their tools"),
    ("workflow", "Waves, gate, git and branches"),
    ("handoff", "Write notes for the next session"),
    ("help", "Keys, commands and a health check"),
    ("quit", "End teff"),
];

fn child(parent: &str, name: &str, summary: &str) -> CommandInfo {
    CommandInfo { kind: CommandKind::Child, parent: Some(parent.into()), ..CommandInfo::new(name, summary) }
}

fn old_name(name: &str, canonical: &str, summary: &str) -> CommandInfo {
    CommandInfo { hidden: true, canonical: Some(canonical.into()), ..CommandInfo::new(name, summary) }
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// The sixteen commands, their listed children and some old names, in the order the engine sends them.
fn commands() -> Vec<CommandInfo> {
    let mut list: Vec<CommandInfo> = PRIMARIES.iter().map(|(name, summary)| CommandInfo::new(name, summary)).collect();
    for c in &mut list {
        if c.name == "model" {
            c.args = strings(&["orchestrator", "worker"]);
            c.arg_notes = strings(&["The lead model", "The model that edits"]);
        }
        if c.name == "agents" {
            c.args = strings(&["scout"]);
            c.arg_notes = strings(&["A helper that reads"]);
        }
    }
    let mut add = child("providers", "add", "Connect a provider");
    add.args = strings(&["anthropic", "openai", "custom"]);
    add.arg_notes = strings(&["Claude models", "GPT models", "Your own address"]);
    list.extend([
        add,
        child("providers", "check", "Check the keys"),
        child("providers", "remove", "Forget a key"),
        child("agents", "reply", "Answer an agent"),
        child("agents", "batch", "Run a batch"),
        child("agents", "direct", "Talk to one agent"),
        child("memory", "compile", "Compile the notes"),
        child("memory", "keywords", "Edit the keywords"),
        child("mcp", "add", "Add a server"),
        child("workflow", "waves", "The waves"),
        child("help", "keys", "The keys"),
        child("help", "health", "The health check"),
        old_name("stats", "context", "Show the usage"),
        old_name("budget", "context", "Show the budget"),
        old_name("doctor", "help", "Run the checks"),
    ]);
    list
}

fn labels(commands: &[CommandInfo], input: &str) -> Vec<String> {
    complete::matches(commands, input).into_iter().map(|h| h.label).collect()
}

#[test]
fn bare_slash_lists_the_commands_only() {
    let list = commands();
    let want: Vec<String> = PRIMARIES.iter().map(|(name, _)| format!("/{name}")).collect();
    assert_eq!(labels(&list, "/"), want, "the sixteen, in server order");
    let typing = labels(&list, "/pro");
    assert_eq!(typing.first().map(String::as_str), Some("/providers"), "a name being typed: {typing:?}");
    assert!(typing.iter().all(|l| !l.contains(' ')), "no child before a space: {typing:?}");
    let m = labels(&list, "/m");
    assert_eq!(
        m.iter().take(3).map(String::as_str).collect::<Vec<_>>(),
        ["/model", "/memory", "/mcp"],
        "server order inside a match: {m:?}"
    );
    assert!(m.iter().all(|l| !l.contains(' ')), "no child before a space: {m:?}");
}

#[test]
fn children_show_after_a_space() {
    let list = commands();
    assert_eq!(labels(&list, "/providers"), ["/providers"], "one row before the space");
    assert_eq!(labels(&list, "/providers "), ["/providers add", "/providers check", "/providers remove"]);
    let add = complete::matches(&list, "/providers add ");
    assert_eq!(
        add.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(),
        ["/providers add anthropic", "/providers add openai", "/providers add custom"],
        "the arguments of a child"
    );
    assert_eq!(
        add.iter().map(|h| h.summary.as_str()).collect::<Vec<_>>(),
        ["Claude models", "GPT models", "Your own address"],
        "each with its note"
    );
    assert_eq!(labels(&list, "/providers add ope"), ["/providers add openai"], "filtered by the text after the space");
    let model = complete::matches(&list, "/model ");
    assert_eq!(model.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(), ["/model orchestrator", "/model worker"]);
    assert_eq!(
        model.iter().map(|h| h.summary.as_str()).collect::<Vec<_>>(),
        ["The lead model", "The model that edits"],
        "the arguments of a command with their notes"
    );
    assert_eq!(
        labels(&list, "/agents "),
        ["/agents reply", "/agents batch", "/agents direct", "/agents scout"],
        "the children, then the arguments"
    );
    assert!(labels(&list, "/quit ").is_empty(), "nothing to offer: no list");
    assert!(labels(&list, "/help keys ").is_empty(), "a child without arguments offers nothing");
}

#[test]
fn old_names_find_their_command() {
    let list = commands();
    let found = complete::matches(&list, "/sta");
    let context = found.iter().find(|h| h.label == "/context").unwrap_or_else(|| panic!("/sta finds context: {found:?}"));
    assert_eq!(context.summary, "What fills the context, and the cost", "under the new name, with its own summary");
    assert!(!found.iter().any(|h| h.label == "/stats"), "the old name is not a row of its own: {found:?}");
    let whole = complete::matches(&list, "/doctor");
    let first = whole.first().unwrap_or_else(|| panic!("/doctor finds a row"));
    assert_eq!(first.label, "/doctor", "a whole old name shows itself");
    assert_eq!(first.summary, "Keys, commands and a health check", "with the summary of its command");
}

#[test]
fn trailing_space_enter_runs_the_name() {
    let list = commands();
    let send = |text: &str| Enter::Send(text.to_owned());
    assert_eq!(complete::enter(&list, "/providers ", 0), send("/providers"), "a trailing space runs the bare name");
    assert_eq!(complete::enter(&list, "/providers", 0), send("/providers"));
    assert_eq!(complete::enter(&list, "/providers-add", 0), send("/providers-add"), "the old spelling still runs");
    assert_eq!(complete::enter(&list, "/providers:add", 0), send("/providers:add"), "so does the colon");
    assert_eq!(complete::enter(&list, "/providers add", 0), send("/providers add"));
}

fn line_text(line: &RLine<'static>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn slash_list_is_capped_at_ten() {
    let list: Vec<CommandInfo> =
        (0..40).map(|i| CommandInfo::new(&format!("cmd{i:02}"), &format!("Summary {i}"))).collect();
    let padded = complete::lines_full(&list, "/", 0, 60, 30);
    let rows: Vec<String> = padded.iter().map(line_text).collect();
    assert_eq!(rows.iter().filter(|r| r.contains("/cmd")).count(), 10, "ten rows: {rows:#?}");
    let more = format!("{}+30 more", " ".repeat(usize::from(space::TEXT)));
    assert_eq!(rows.iter().filter(|r| r.trim_end() == more).count(), 1, "then how many more, in the text column: {rows:#?}");
    assert!(!rows.iter().any(|r| r.contains("matches")), "no count of matches: {rows:#?}");
    assert!(rows.iter().all(|r| UnicodeWidthStr::width(r.as_str()) <= 60), "no row is wider than the prompt: {rows:#?}");
    let tight = complete::lines_full(&list, "/", 0, 60, 20);
    assert_eq!(tight.len(), usize::from(space::SLASH_MAX) + 1, "the rows of the table and the more row, no padding under 24 rows");
    assert_eq!(padded.len(), tight.len() + 2 * usize::from(space::PAD), "one padding row above and below from 24 rows");
    assert!(rows.first().is_some_and(|r| r.trim().is_empty()) && rows.last().is_some_and(|r| r.trim().is_empty()), "the padding is blank: {rows:#?}");
    let chosen = padded.iter().find(|l| line_text(l).contains("/cmd00")).expect("the selected row");
    assert_eq!(line_text(chosen).chars().nth(usize::from(space::ROW_BAR)), Some('\u{2503}'), "the selected row has the bar in the first column");
    assert!(chosen.spans.iter().all(|s| s.style.bg == palette::surface(Token::Select)), "and the Select background over the whole row");
    assert_eq!(UnicodeWidthStr::width(line_text(chosen).as_str()), 60, "the tint runs to the last column");
    let other = padded.iter().find(|l| line_text(l).contains("/cmd01")).expect("another row");
    assert!(!other.spans.iter().any(|s| s.content.contains('\u{2503}')), "only the selected row has the bar");
    assert!(other.spans.iter().any(|s| s.style.bg == palette::surface(Token::Panel)), "the list stands on the panel");
    let second = complete::lines_full(&list, "/", 1, 60, 30);
    assert!(second.iter().find(|l| line_text(l).contains("/cmd01")).is_some_and(|l| l.spans.iter().any(|s| s.content.contains('\u{2503}'))), "the bar follows the selection");
}
