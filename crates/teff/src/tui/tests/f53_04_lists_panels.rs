//! Frozen tests of the `/` list, the command palette, the context bar and the activity panel of the full screen.

use std::collections::BTreeSet;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Line as RLine;
use teff_core::commands::settings_index;
use teff_core::protocol::{
    AgentId, BarPart, CommandInfo, CommandKind, Event, JobId, JobInfo, JobOrigin, JobState, MessageInfo, MessageKind,
    MessageStatus, Op, OrchestratorInfo, OrchestratorState, Role, SessionId, StatsSpan, StatsTone, StatsView,
    StatsViewLine,
};
use unicode_width::UnicodeWidthStr;

use super::{app, key};
use crate::tui::activity::{self, ActivityKey, ActivityState, Tab};
use crate::tui::app::App;
use crate::tui::block::Action;
use crate::tui::cmdpalette::{self, PaletteKey, PaletteState};
use crate::tui::complete::{self, Group, Hit};
use crate::tui::marks::{self, Mark};
use crate::tui::space::{self, Size};
use crate::tui::theme::{self, Depth, Token};
use crate::tui::{palette, parts, stats_view};

// ---- shared helpers ----

fn text_of(line: &RLine<'static>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn fg(token: Token) -> Color {
    theme::color_at(token, theme::depth(), true).expect("a colour at this depth")
}

/// The colour a span of this token carries; plain text keeps the colour of the terminal and carries none.
fn drawn(token: Token) -> Option<Color> {
    theme::color_at(token, theme::depth(), true)
}

fn bg(token: Token) -> Color {
    palette::surface(token).expect("a surface colour at this depth")
}

fn from_col(text: &str, col: u16) -> String {
    text.chars().skip(usize::from(col)).collect()
}

// ---- the `/` list ----

const COMMANDS: [(&str, &str); 16] = [
    ("new", "Start a fresh session"),
    ("resume", "Open an earlier session"),
    ("model", "Choose the models"),
    ("settings", "Change how teff works"),
    ("compact", "Shrink the context now"),
    ("providers", "Connect model providers"),
    ("agents", "Running agents and replies"),
    ("context", "What fills the context"),
    ("permissions", "What teff may do alone"),
    ("memory", "What teff remembers here"),
    ("skills", "Show and hide skills"),
    ("mcp", "MCP servers and their tools"),
    ("workflow", "Waves, gate, git, branches"),
    ("handoff", "Notes for the next session"),
    ("help", "Keys, commands, health"),
    ("quit", "End teff"),
];

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn child(parent: &str, name: &str, summary: &str) -> CommandInfo {
    CommandInfo { kind: CommandKind::Child, parent: Some(parent.into()), ..CommandInfo::new(name, summary) }
}

fn old_name(name: &str, canonical: &str, summary: &str) -> CommandInfo {
    CommandInfo { hidden: true, canonical: Some(canonical.into()), ..CommandInfo::new(name, summary) }
}

fn extra(kind: CommandKind, name: &str, summary: &str) -> CommandInfo {
    CommandInfo { kind, ..CommandInfo::new(name, summary) }
}

/// The sixteen commands with their children, old names and model words, as the engine sends them.
fn commands() -> Vec<CommandInfo> {
    let mut list: Vec<CommandInfo> = COMMANDS.iter().map(|(name, summary)| CommandInfo::new(name, summary)).collect();
    for c in &mut list {
        if c.name == "model" {
            c.args = strings(&["orchestrator", "worker", "turbo-1"]);
        }
    }
    list.extend([
        child("providers", "add", "Connect a provider"),
        child("providers", "check", "Check the keys"),
        child("providers", "remove", "Forget a key"),
        child("agents", "reply", "Answer an agent"),
        child("memory", "keywords", "Edit the keywords"),
        old_name("config", "settings", "Change how teff works"),
        old_name("login", "providers", "Connect model providers"),
        old_name("stats", "context", "What fills the context"),
    ]);
    list
}

/// Every setting the engine lists; `theme` is a word of the screen setting.
fn settings_rows() -> Vec<CommandInfo> {
    let mut rows = settings_index::command_rows();
    for row in &mut rows {
        if row.name == "general.output_style" {
            row.keywords.push("theme".into());
        }
    }
    rows
}

fn catalogue() -> Vec<CommandInfo> {
    let mut list = commands();
    list.push(extra(CommandKind::Skill, "zeppelin", "Ship the build"));
    list.push(extra(CommandKind::Agent, "quokka", "Finds where something lives"));
    list.extend(settings_rows());
    list
}

fn label_of(c: &CommandInfo) -> String {
    match &c.parent {
        Some(parent) => format!("/{parent} {}", c.name),
        None => format!("/{}", c.name),
    }
}

fn is_hint(hit: &Hit) -> bool {
    hit.label.starts_with("/settings ")
}

#[test]
fn slash_has_commands_only() {
    let list = catalogue();
    let known: BTreeSet<String> = list
        .iter()
        .filter(|c| matches!(c.kind, CommandKind::Command | CommandKind::Child))
        .map(label_of)
        .collect();
    let check = |input: &str| -> usize {
        let hits = complete::commands_only(&list, input);
        for hit in &hits {
            assert_eq!(hit.group, Group::Commands, "{input}: only the Commands group: {hit:?}");
            assert!(!hit.label.starts_with("Settings:"), "{input}: no setting row: {hit:?}");
            assert!(known.contains(&hit.label) || is_hint(hit), "{input}: {hit:?} is no command and no hint row");
        }
        hits.len()
    };
    let mut seen = 0;
    for letter in 'a'..='z' {
        seen += check(&format!("/{letter}"));
    }
    assert!(seen > 0, "some letter lists a command");
    let mut words: BTreeSet<String> = BTreeSet::new();
    for c in &list {
        for source in std::iter::once(c.name.as_str()).chain(c.keywords.iter().map(String::as_str)) {
            let word: String = source.to_lowercase().chars().take(3).collect();
            if word.chars().count() == 3 && word.chars().all(char::is_alphanumeric) {
                words.insert(word);
            }
        }
    }
    assert!(words.len() > 40, "the words of every kind of row: {}", words.len());
    let rows: usize = words.iter().map(|word| check(&format!("/{word}"))).sum();
    assert!(rows > 0, "three-letter words list rows");
}

#[test]
fn a_setting_word_gives_one_command() {
    let list = catalogue();
    for (word, tab) in [("rtk", "context"), ("theme", "screen"), ("commit", "git"), ("reviews", "work")] {
        let hits = complete::commands_only(&list, &format!("/{word}"));
        assert_eq!(hits.len(), 1, "/{word} gives one row: {hits:?}");
        let hit = &hits[0];
        assert_eq!(hit.label, format!("/settings {tab}"), "/{word} names the tab that holds it");
        assert!(hit.summary.starts_with('"') && hit.summary.ends_with("\" is set there"), "/{word}: {:?}", hit.summary);
        assert!(hit.run.starts_with("/settings") && hit.run.ends_with(word), "enter opens it with the word as search: {hit:?}");
    }
    // every setting can be found by one of its words
    let only_commands = commands();
    let mut full = only_commands.clone();
    full.extend(settings_rows());
    let mut tried = 0;
    for row in settings_rows() {
        let Some(word) = row.keywords.iter().find(|k| k.chars().count() >= 4 && k.chars().all(char::is_alphabetic)) else {
            continue;
        };
        if !complete::matches(&only_commands, &format!("/{word}")).is_empty() {
            continue;
        }
        let hits = complete::commands_only(&full, &format!("/{word}"));
        assert!(!hits.is_empty(), "/{word} (a word of {}) finds nothing", row.name);
        assert!(hits.iter().all(is_hint), "/{word}: only hint rows: {hits:?}");
        assert_eq!(hits.len(), 1, "/{word}: one row for all the settings it names: {hits:?}");
        tried += 1;
    }
    assert!(tried > 20, "the sweep covered the settings: {tried}");
}

#[test]
fn skill_agent_model_words() {
    let list = catalogue();
    for (word, label) in [("zep", "/skills"), ("quo", "/agents"), ("turbo", "/model")] {
        let hits = complete::commands_only(&list, &format!("/{word}"));
        assert_eq!(hits.len(), 1, "/{word} gives one row: {hits:?}");
        assert_eq!(hits[0].label, label, "/{word}");
        assert_eq!(hits[0].group, Group::Commands, "/{word}");
        assert!(hits[0].run.starts_with(label) && hits[0].run.ends_with(word), "enter opens it with the word as search: {:?}", hits[0]);
    }
    let mut both = catalogue();
    both.push(extra(CommandKind::Skill, "rtkfix", "Mend the shell rewrite"));
    both.push(extra(CommandKind::Agent, "rtkscout", "Reads the shell output"));
    let labels: Vec<String> = complete::commands_only(&both, "/rtk").into_iter().map(|h| h.label).collect();
    assert_eq!(labels.len(), 3, "a setting, a skill and an agent, one row each: {labels:?}");
    assert_eq!(labels[0], "/settings context", "settings come first: {labels:?}");
    assert!(labels.contains(&"/skills".to_owned()) && labels.contains(&"/agents".to_owned()), "{labels:?}");
}

#[test]
fn old_names_lead_to_the_new_one() {
    let mut list = catalogue();
    list.push(extra(CommandKind::Skill, "loginkit", "A skill with a name like it"));
    list.push(extra(CommandKind::Skill, "configure-things", "Another one"));
    for (old, label, summary) in [
        ("config", "/config", "Change how teff works"),
        ("login", "/login", "Connect model providers"),
    ] {
        let hits = complete::commands_only(&list, &format!("/{old}"));
        let first = hits.first().unwrap_or_else(|| panic!("/{old} lists a row"));
        assert_eq!(first.label, label, "/{old}: the old name comes first: {hits:?}");
        assert_eq!(first.summary, summary, "/{old} shows the command that replaced it");
        assert!(hits.iter().all(|h| h.group == Group::Commands), "/{old}: commands only: {hits:?}");
    }
    // an exact name comes before a longer one that the server listed first
    let mut near = commands();
    near.insert(0, CommandInfo::new("skillset", "Sets of skills"));
    let hits = complete::commands_only(&near, "/skills");
    assert_eq!(hits.first().map(|h| h.label.as_str()), Some("/skills"), "an exact command comes first: {hits:?}");
}

/// The item rows of a list: the lines whose text starts in the text column with a `/`.
fn item_rows<'a>(lines: &'a [RLine<'static>]) -> Vec<&'a RLine<'static>> {
    lines.iter().filter(|l| text_of(l).chars().nth(usize::from(space::TEXT)) == Some('/')).collect()
}

fn check_columns(lines: &[RLine<'static>], want: &[(String, String)], width: u16) {
    let items = item_rows(lines);
    assert_eq!(items.len(), want.len(), "the item rows: {lines:?}");
    let longest = want.iter().map(|(label, _)| label.chars().count()).max().unwrap_or(0);
    let desc_col = space::TEXT + u16::try_from(space::slash_label(longest)).expect("a small column");
    for (line, (label, summary)) in items.iter().zip(want) {
        let text = text_of(line);
        assert!(from_col(&text, space::TEXT).starts_with(label.as_str()), "{width}: the label stands in the text column: {text:?}");
        assert!(from_col(&text, desc_col).starts_with(summary.as_str()), "{width}: the description stands beside its label: {text:?}");
        assert_eq!(width_of(&text), usize::from(width), "{width}: the row fills the width: {text:?}");
    }
}

#[test]
fn slash_fills_the_width() {
    let list = commands();
    let first: Vec<(String, String)> =
        COMMANDS[..usize::from(space::SLASH_MAX)].iter().map(|(n, s)| (format!("/{n}"), (*s).to_owned())).collect();
    let pad = usize::from(space::PAD);
    for width in [60u16, 80, 100, 188] {
        let lines = complete::lines_full(&list, "/", 0, width, 30);
        assert_eq!(lines.len(), 2 * pad + usize::from(space::SLASH_MAX) + 1, "{width}: padding, ten rows, the more row: {lines:?}");
        for (i, line) in lines.iter().enumerate() {
            let text = text_of(line);
            assert_eq!(width_of(&text), usize::from(width), "{width}: the ground runs edge to edge: {text:?}");
            let ground = if i == pad { bg(Token::Select) } else { bg(Token::Panel) };
            assert!(line.spans.iter().all(|s| s.style.bg == Some(ground)), "{width}: one ground on row {i}: {line:?}");
        }
        check_columns(&lines, &first, width);
        let chosen = &lines[pad];
        let bar = chosen.spans.iter().find(|s| s.content.contains('\u{2503}')).expect("the bar of the chosen row");
        assert_eq!(bar.style.fg, Some(fg(Token::Path)), "{width}: the bar is cyan");
        assert_eq!(text_of(chosen).chars().nth(usize::from(space::ROW_BAR)), Some('\u{2503}'), "{width}: the bar stands in its column");
        let more = &lines[lines.len() - 1 - pad];
        let want = format!("{}+{} more", " ".repeat(usize::from(space::TEXT)), COMMANDS.len() - usize::from(space::SLASH_MAX));
        assert_eq!(text_of(more).trim_end(), want, "{width}: the count stands in the text column");
        assert!(more.spans.iter().any(|s| s.content.contains("more") && s.style.fg == Some(fg(Token::Dim))), "{width}: the count is dim: {more:?}");
    }
    let kids = complete::lines_full(&list, "/providers ", 0, 80, 30);
    let want: Vec<(String, String)> = [("/providers add", "Connect a provider"), ("/providers check", "Check the keys"), ("/providers remove", "Forget a key")]
        .iter()
        .map(|(l, s)| ((*l).to_owned(), (*s).to_owned()))
        .collect();
    check_columns(&kids, &want, 80);
}

#[test]
fn slash_on_a_low_screen() {
    let list: Vec<CommandInfo> =
        (0..40).map(|i| CommandInfo::new(&format!("cmd{i:02}"), &format!("Summary {i}"))).collect();
    let (width, rows) = (60u16, 15u16);
    for selected in [0usize, 4, 5, 9, 10, 25, 39] {
        let lines = complete::lines_full(&list, "/", selected, width, rows);
        let shown = item_rows(&lines).len();
        assert!(shown >= usize::from(space::MIN_LIST), "{selected}: at least {} rows at 60x15: {lines:?}", space::MIN_LIST);
        assert!(shown <= usize::from(space::SLASH_MAX), "{selected}: at most ten rows on a low screen: {shown}");
        assert!(lines.len() <= usize::from(rows) - 4, "{selected}: the list leaves the first row, the prompt, the model line and the foot row: {}", lines.len());
        let marked: Vec<String> = lines.iter().map(text_of).filter(|t| t.contains('\u{2503}')).collect();
        assert_eq!(marked.len(), 1, "{selected}: one chosen row: {lines:?}");
        assert!(from_col(&marked[0], space::TEXT).starts_with(&format!("/cmd{selected:02}")), "{selected}: the chosen row shows: {marked:?}");
        assert!(lines.iter().map(text_of).any(|t| t.contains("more")), "{selected}: the rest is counted: {lines:?}");
    }
}

#[test]
fn slash_long_description() {
    let long = "Plan the work in small units, gate each one, commit on a branch and merge it when the checks pass";
    let list = vec![
        CommandInfo::new("new", "Start a fresh session"),
        CommandInfo::new("workflow", long),
        CommandInfo::new("help", "Keys and health"),
    ];
    for width in [60u16, 80, 100] {
        assert!(parts::wrap_at(long, parts::text_width(usize::from(width))).len() <= 2, "{width}: two rows hold the text");
        let lines = complete::lines_full(&list, "/", 1, width, 30);
        let items = item_rows(&lines);
        assert_eq!(items.len(), 3, "{width}: the three commands: {lines:?}");
        let rest: Vec<&RLine<'static>> =
            lines.iter().filter(|l| !text_of(l).trim().is_empty() && text_of(l).chars().nth(usize::from(space::TEXT)) != Some('/')).collect();
        assert!(!rest.is_empty() && rest.len() <= 2, "{width}: one or two rows under the list: {lines:?}");
        let joined: Vec<String> = rest.iter().map(|l| text_of(l).trim().to_owned()).collect();
        assert_eq!(joined.join(" "), long, "{width}: the whole text of the chosen row is on the screen");
        for line in rest {
            let text = text_of(line);
            assert_eq!(text.len() - text.trim_start().len(), usize::from(space::TEXT), "{width}: the text starts in the text column: {text:?}");
            assert_eq!(width_of(&text), usize::from(width), "{width}: the ground fills the row");
            assert!(line.spans.iter().all(|s| s.style.bg == Some(bg(Token::Panel))), "{width}: on the ground of the list");
            assert!(line.spans.iter().filter(|s| !s.content.trim().is_empty()).all(|s| s.style.fg == Some(fg(Token::Dim))), "{width}: dim");
        }
    }
    let lines = complete::lines_full(&list, "/", 0, 60, 30);
    let rows: Vec<String> = lines.iter().map(text_of).collect();
    assert!(!rows.iter().any(|r| r.contains("merge it")), "a row that is not chosen shows no second text: {rows:?}");
}

// ---- the palette ----

fn draw_palette(state: &PaletteState, width: u16, rows: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, rows)).unwrap();
    terminal.draw(|f| cmdpalette::draw(f, Rect::new(0, 0, width, rows), state)).unwrap();
    terminal.backend().buffer().clone()
}

fn typed(state: &mut PaletteState, text: &str) {
    for c in text.chars() {
        state.on_key(key(KeyCode::Char(c)));
    }
}

fn buffer_rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect()
}

/// The rows the panel covers: those with a cell on the panel or the selection ground.
fn panel_extent(buf: &Buffer) -> Vec<u16> {
    let (panel, select) = (bg(Token::Panel), bg(Token::Select));
    (0..buf.area.height).filter(|y| (0..buf.area.width).any(|x| buf[(x, *y)].bg == panel || buf[(x, *y)].bg == select)).collect()
}

#[test]
fn palette_is_as_tall_as_its_list() {
    let width = 100u16;
    let measure = |n: usize, rows: u16| -> (u16, u16) {
        let list: Vec<CommandInfo> = (0..n).map(|i| CommandInfo::new(&format!("qz{i:02}"), "A short summary")).collect();
        let mut state = PaletteState::new(&list);
        typed(&mut state, "qz");
        assert_eq!(state.shown.len(), n, "the query keeps the {n} commands and no action");
        let extent = panel_extent(&draw_palette(&state, width, rows));
        let (first, last) = (*extent.first().expect("a panel"), *extent.last().expect("a panel"));
        assert_eq!(usize::from(last - first) + 1, extent.len(), "the panel is one block of rows: {extent:?}");
        (u16::try_from(extent.len()).expect("a small height"), first)
    };
    let size = Size::of(width, 40);
    let (h5, y5) = measure(5, 40);
    assert!(h5 > 5 && h5 <= 5 + 10, "the panel holds its five rows and a few of chrome: {h5}");
    for n in 5..9 {
        assert_eq!(measure(n + 1, 40).0, measure(n, 40).0 + 1, "one more command, one more row (from {n})");
    }
    assert_eq!(y5, size.panel_y(h5), "the panel is centred on the whole screen");
    let (h60, y60) = measure(60, 40);
    assert_eq!(h60, size.panel_h(u16::MAX), "sixty commands fill the screen less two rows");
    assert_eq!(y60, size.panel_y(h60));
    let tall = Size::of(width, 60);
    assert_eq!(measure(60, 60).0, tall.panel_h(u16::MAX), "at 60 rows the panel is as tall as the screen allows");
}

#[test]
fn palette_order_and_columns() {
    let mut list: Vec<CommandInfo> = [("new", "Start a fresh session"), ("model", "Choose the models"), ("help", "Keys, commands, health")]
        .iter()
        .map(|(n, s)| CommandInfo::new(n, s))
        .collect();
    list.push(CommandInfo::new("workflow", "Plan the work in small units and merge when checks pass"));
    list.extend(settings_rows());
    let state = PaletteState::new(&list);
    let kinds: Vec<bool> = state.shown.iter().map(|i| matches!(state.rows[*i].action, Action::Slash(_))).collect();
    let last_command = kinds.iter().rposition(|k| *k).expect("a command row");
    let first_action = kinds.iter().position(|k| !*k).expect("an action row");
    assert!(last_command < first_action, "commands come first, then the actions of the screen: {kinds:?}");
    let buf = draw_palette(&state, 100, 40);
    let rows = buffer_rows(&buf);
    assert!(!rows.iter().any(|r| r.contains('\u{2026}')), "no cut sign at 100 columns: {rows:#?}");
    let at = |probe: &str| rows.iter().position(|r| r.contains(probe)).unwrap_or_else(|| panic!("no row holds {probe:?}: {rows:#?}"));
    assert!(at("/workflow") < at("Find in transcript"), "the commands stand above the actions: {rows:#?}");
    let col = |probe: &str| {
        let row = &rows[at(probe)];
        row.find(probe).map(|b| width_of(&row[..b])).unwrap_or_default()
    };
    assert_eq!(col("/new"), col("/model"), "labels share a column");
    assert_eq!(col("Start a fresh session"), col("Choose the models"), "descriptions share a column");
    assert_eq!(col("Start a fresh session"), col("ctrl+f"), "the key of an action stands in the description column");
    assert!(col("Start a fresh session") > col("/new") + "/new".len(), "the description is right of its label");
    // typing finds settings too
    let mut typing = PaletteState::new(&list);
    typed(&mut typing, "rtk");
    let found: Vec<&str> = typing.shown.iter().map(|i| typing.rows[*i].label.as_str()).collect();
    assert_eq!(found, ["/settings context"], "a setting word gives one row");
    let item = &typing.rows[typing.shown[0]];
    assert!(item.hint.starts_with('"') && item.hint.ends_with("\" is set there"), "{:?}", item.hint);
    assert!(matches!(typing.on_key(key(KeyCode::Enter)), PaletteKey::Run(Action::Slash(n)) if n.starts_with("settings")));
}

// ---- the context bar ----

const COLS: u16 = 80;
const TONES: [StatsTone; 8] = [
    StatsTone::Plain,
    StatsTone::Shell,
    StatsTone::Ok,
    StatsTone::Agent,
    StatsTone::Path,
    StatsTone::Warn,
    StatsTone::Number,
    StatsTone::Line,
];
const BAR: char = '\u{2588}';

fn part(label: &str, tokens: u64, permille: u16, tone: StatsTone) -> BarPart {
    BarPart { label: label.to_owned(), tokens, permille, tone }
}

fn span(text: &str, tone: StatsTone) -> StatsSpan {
    StatsSpan { text: text.to_owned(), tone }
}

fn title(label: &str) -> StatsViewLine {
    StatsViewLine { key: label.replace(' ', "_"), section: true, label: label.into(), value: Vec::new() }
}

fn note(spans: Vec<StatsSpan>) -> StatsViewLine {
    StatsViewLine { key: "context.total".into(), section: false, label: String::new(), value: spans }
}

fn fact(label: &str, value: &str, tone: StatsTone) -> StatsViewLine {
    StatsViewLine { key: label.replace(' ', "_"), section: false, label: label.into(), value: vec![span(value, tone)] }
}

/// The eight parts of a 200k window, in the order and with the tones the engine sends.
fn known_parts() -> Vec<BarPart> {
    vec![
        part("Messages", 40_000, 200, StatsTone::Plain),
        part("Tool results", 20_000, 100, StatsTone::Shell),
        part("Files and instructions", 10_000, 50, StatsTone::Ok),
        part("Tools", 6_000, 30, StatsTone::Agent),
        part("System prompt", 4_000, 20, StatsTone::Path),
        part("Memory", 2_000, 10, StatsTone::Warn),
        part("Vocabulary", 2_000, 10, StatsTone::Number),
        part("Free", 116_000, 580, StatsTone::Line),
    ]
}

fn context_view(bar: Vec<BarPart>, summary: Vec<StatsSpan>) -> StatsView {
    StatsView {
        menu: "context".into(),
        title: "Context and cost".into(),
        lines: vec![
            title("Context window"),
            note(summary),
            title("Spend"),
            fact("This session", "$0.42", StatsTone::Plain),
            fact("Read from the cache", "81%", StatsTone::Ok),
            fact("Failed calls", "3", StatsTone::Err),
            fact("Subagents", "$0.18", StatsTone::Agent),
        ],
        bar,
        ..StatsView::default()
    }
}

fn known_view() -> StatsView {
    context_view(
        known_parts(),
        vec![span("84k of 200k tokens", StatsTone::Plain), span("   shrinks by itself at 60%", StatsTone::Dim)],
    )
}

fn body_lines(view: &StatsView, cols: u16) -> Vec<RLine<'static>> {
    stats_view::body(view, cols, true).0
}

fn bar_line<'a>(lines: &'a [RLine<'static>]) -> (usize, &'a RLine<'static>) {
    let at: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| text_of(l).contains(BAR)).map(|(i, _)| i).collect();
    assert_eq!(at.len(), 1, "one row of bar: {:?}", lines.iter().map(text_of).collect::<Vec<_>>());
    (at[0], &lines[at[0]])
}

fn cells_in(line: &RLine<'static>, colour: Option<Color>) -> usize {
    line.spans.iter().filter(|s| s.style.fg == colour).map(|s| s.content.chars().filter(|c| *c == BAR).count()).sum()
}

fn tokens_of(word: &str) -> Option<f64> {
    let (number, factor) = match word.chars().last()? {
        'k' => (&word[..word.len() - 1], 1_000.0),
        'M' => (&word[..word.len() - 1], 1_000_000.0),
        _ => (word, 1.0),
    };
    number.parse::<f64>().ok().map(|n| n * factor)
}

fn right_edge(line: &str) -> usize {
    width_of(line.trim_end())
}

#[test]
fn bar_cells_add_up() {
    let mut seed = 11u64;
    let mut next = move || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as u16
    };
    for split in 0..20 {
        let count = usize::from(next() % 8) + 1;
        let mut shares: Vec<u16> = (0..count).map(|_| next() % 700).collect();
        let sum: u16 = shares.iter().sum::<u16>().max(1);
        for s in &mut shares {
            *s = (u32::from(*s) * 1000 / u32::from(sum)) as u16;
        }
        let bar: Vec<BarPart> =
            shares.iter().zip(TONES).enumerate().map(|(i, (s, tone))| part(&format!("Part {i}"), u64::from(*s) * 100, *s, tone)).collect();
        let colours: Vec<Option<Color>> = bar.iter().map(|p| drawn(parts::tone_token(p.tone))).collect();
        for cols in [30u16, 48, 66, 84, 104] {
            let view = context_view(bar.clone(), vec![span("1k of 2k tokens", StatsTone::Plain)]);
            let lines = body_lines(&view, cols);
            let (_, row) = bar_line(&lines);
            let total = text_of(row).chars().filter(|c| *c == BAR).count();
            assert!(total + 12 >= usize::from(cols), "split {split} at {cols}: the bar fills the row but for the percent: {total}");
            let seen: Vec<usize> = colours.iter().map(|c| cells_in(row, *c)).collect();
            assert_eq!(seen.iter().sum::<usize>(), total, "split {split} at {cols}: every cell has the colour of a part");
            assert_eq!(seen, parts::bar_cells(&bar, total), "split {split} at {cols}: the cells of {shares:?}");
            for (cells, p) in seen.iter().zip(&bar) {
                assert!(p.tokens == 0 || *cells >= 1, "split {split} at {cols}: a part that is not 0 is lost: {shares:?} {seen:?}");
            }
        }
    }
}

#[test]
fn bar_colours_and_legend() {
    let bar = known_parts();
    let lines = body_lines(&known_view(), COLS);
    let rows: Vec<String> = lines.iter().map(text_of).collect();
    let trimmed: Vec<&str> = rows.iter().map(|r| r.trim()).collect();
    assert_eq!(trimmed[0], "Context window", "{rows:#?}");
    assert!(trimmed[1].contains(BAR) && trimmed[1].contains("42%"), "the bar and the percent of the window: {rows:#?}");
    assert_eq!(trimmed[2], "84k of 200k tokens   shrinks by itself at 60%", "under the bar: {rows:#?}");
    let order = [Token::Text, Token::Shell, Token::Ok, Token::Agent, Token::Path, Token::Warn, Token::SynNumber, Token::Line];
    let tokens = [40_000.0, 20_000.0, 10_000.0, 6_000.0, 4_000.0, 2_000.0, 2_000.0, 116_000.0];
    let percent = ["20%", "10%", "5%", "3%", "2%", "1%", "1%", "58%"];
    let (_, row) = bar_line(&lines);
    let mut edges = vec![right_edge(&rows[1])];
    for (i, p) in bar.iter().enumerate() {
        assert_eq!(cells_in(row, drawn(order[i])), parts::bar_cells(&bar, text_of(row).chars().filter(|c| *c == BAR).count())[i], "{}: the colour of the table in the bar", p.label);
        let at = 3 + i;
        let (glyph, token) = marks::mark(Mark::Legend(parts::tone_token(p.tone)), false);
        assert_eq!(token, order[i], "{}: the legend square has the colour of the table", p.label);
        assert!(trimmed[at].starts_with(glyph), "{}: the square starts the legend row: {rows:#?}", p.label);
        assert!(trimmed[at][glyph.len()..].trim_start().starts_with(p.label.as_str()), "{}: then the name", p.label);
        let words: Vec<&str> = trimmed[at].split_whitespace().collect();
        assert_eq!(words[words.len() - 1], percent[i], "{}: the percent ends the row", p.label);
        let shown = tokens_of(words[words.len() - 2]).unwrap_or_else(|| panic!("{}: tokens before the percent: {:?}", p.label, trimmed[at]));
        assert!((shown - tokens[i]).abs() <= tokens[i] * 0.06, "{}: {shown} tokens against {}", p.label, tokens[i]);
        let square = lines[at].spans.iter().find(|s| s.content.contains(glyph)).expect("the square");
        assert_eq!(square.style.fg, drawn(order[i]), "{}: the square is drawn in its colour", p.label);
        edges.push(right_edge(&rows[at]));
    }
    let ends: BTreeSet<usize> = (3..11)
        .map(|at| {
            let row = trimmed[at];
            let cut = row.rfind(percent[at - 3]).expect("the percent");
            row[..cut].trim_end().chars().count()
        })
        .collect();
    assert_eq!(ends.len(), 1, "the tokens are right-aligned in one column: {rows:#?}");
    // the spend stands under the legend after a blank row; its values are right-aligned
    assert_eq!(trimmed[11], "", "a blank row before a section title: {rows:#?}");
    assert_eq!(trimmed[12], "Spend", "{rows:#?}");
    for (at, label) in [(13, "This session"), (14, "Read from the cache"), (15, "Failed calls"), (16, "Subagents")] {
        assert!(trimmed[at].starts_with(label), "{rows:#?}");
        edges.push(right_edge(&rows[at]));
    }
    let same: BTreeSet<usize> = edges.iter().copied().collect();
    assert_eq!(same.len(), 1, "the percent, the tokens and the values end in one column: {edges:?} {rows:#?}");
    let coloured = |at: usize, word: &str| lines[at].spans.iter().find(|s| s.content.trim() == word).and_then(|s| s.style.fg);
    assert_eq!(coloured(15, "3"), Some(fg(Token::Err)), "Err is red: {rows:#?}");
    assert_eq!(coloured(16, "$0.18"), Some(fg(Token::Agent)), "Agent is purple: {rows:#?}");
}

#[test]
fn bar_without_a_window() {
    let used = vec![
        part("Messages", 20_000, 500, StatsTone::Plain),
        part("Tool results", 8_000, 200, StatsTone::Shell),
        part("Files and instructions", 4_000, 100, StatsTone::Ok),
        part("Tools", 4_000, 100, StatsTone::Agent),
        part("System prompt", 2_000, 50, StatsTone::Path),
        part("Memory", 1_000, 25, StatsTone::Warn),
        part("Vocabulary", 1_000, 25, StatsTone::Number),
    ];
    let summary = vec![span("40k tokens", StatsTone::Plain), span("   the size of this model's window is not known", StatsTone::Dim)];
    let lines = body_lines(&context_view(used.clone(), summary), COLS);
    let rows: Vec<String> = lines.iter().map(text_of).collect();
    let (at, row) = bar_line(&lines);
    assert_eq!(at, 1, "the bar stands under the title: {rows:#?}");
    let right = rows[at].trim().trim_start_matches(BAR).trim();
    let first = right.split_whitespace().next().unwrap_or_default();
    assert_eq!(tokens_of(first), Some(40_000.0), "the tokens stand at the right of the bar: {right:?}");
    assert_eq!(cells_in(row, drawn(Token::Line)), 0, "no free part in the bar");
    let context: Vec<&String> = rows.iter().take_while(|r| !r.trim().is_empty()).collect();
    assert_eq!(context.len(), 3 + used.len(), "title, bar, text and one legend row per part: {rows:#?}");
    assert!(context.iter().all(|r| !r.contains('%')), "no percent without a window: {context:?}");
    assert!(!context.iter().any(|r| r.contains("Free")), "no free part in the legend: {context:?}");
    for (r, p) in context[3..].iter().zip(&used) {
        let words: Vec<&str> = r.split_whitespace().collect();
        let shown = tokens_of(words[words.len() - 1]).unwrap_or_else(|| panic!("{}: tokens end the row: {r:?}", p.label));
        assert!((shown - p.tokens as f64).abs() <= p.tokens as f64 * 0.06, "{}: {shown}", p.label);
    }
}

#[test]
fn bar_without_colour() {
    let bar = known_parts();
    let view = known_view();
    let (lines, _) = stats_view::body_at(&view, COLS, true, Depth::None);
    let rows: Vec<String> = lines.iter().map(text_of).collect();
    assert!(!rows.iter().any(|r| r.contains(BAR)), "no block without colour: {rows:#?}");
    let letters = parts::letters(&bar);
    assert_eq!(letters.iter().collect::<BTreeSet<_>>().len(), bar.len(), "every part has its own letter: {letters:?}");
    let drawn = rows[1].trim_start();
    let run: String = drawn.chars().take_while(|c| !c.is_whitespace()).collect();
    let cells = parts::bar_cells(&bar, run.chars().count());
    let want: String = letters.iter().zip(&cells).map(|(l, n)| l.to_string().repeat(*n)).collect();
    assert_eq!(run, want, "each part is a run of its own letter: {rows:#?}");
    for (i, (p, letter)) in bar.iter().zip(&letters).enumerate() {
        let row = rows[3 + i].trim_start();
        assert!(row.starts_with(*letter), "{}: the legend row starts with {letter}: {rows:#?}", p.label);
        assert!(row[1..].trim_start().starts_with(p.label.as_str()), "{}: then the name: {row:?}", p.label);
    }
}

// ---- the activity panel ----

fn start_agent(app: &mut App, id: &str) {
    app.on_event(&Event::SubagentStarted { agent: AgentId::from(id), role: Role::Worker, task: None, session: None });
}

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()).unwrap_or(u64::MAX)
}

fn job(id: u32, command: &str, state: JobState, started_ms: u64) -> JobInfo {
    let ended_ms = (state != JobState::Running).then_some(started_ms + 4_000);
    JobInfo { id: JobId(id), origin: JobOrigin::User, command: command.into(), masked: false, background: false, state, started_ms, ended_ms }
}

fn put_job(app: &mut App, info: JobInfo) {
    app.on_event(&Event::Job { job: info });
}

fn orchestrator(n: u32, state: OrchestratorState) -> OrchestratorInfo {
    OrchestratorInfo {
        agent: AgentId(format!("orchestrator-{n}")),
        n,
        session: SessionId(format!("s{n}")),
        state,
        started: "2026-12-16T10:00:00Z".into(),
        stopped: None,
        expires: None,
    }
}

fn opened(app: &App, tab: Tab) -> ActivityState {
    let mut state = ActivityState::default();
    state.open(app);
    state.tab = tab;
    state.cursor = 0;
    state
}

/// The panel on a terminal of `rows` rows and `width` columns, drawn over its own rect.
fn panel(app: &App, state: &ActivityState, width: u16, rows: u16) -> Buffer {
    let height = activity::height(app, state, rows);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| activity::draw(f, Rect::new(0, 0, width, height), app, state, Instant::now())).unwrap();
    terminal.backend().buffer().clone()
}

fn trimmed_rows(buf: &Buffer) -> Vec<String> {
    buffer_rows(buf).into_iter().map(|r| r.trim_end().to_owned()).collect()
}

fn col_of(row: &str, probe: &str) -> u16 {
    let at = row.find(probe).unwrap_or_else(|| panic!("no {probe:?} in {row:?}"));
    u16::try_from(width_of(&row[..at])).expect("a small column")
}

#[test]
fn panel_height_and_padding() {
    let mut a = app();
    start_agent(&mut a, "worker-1");
    for rows in [15u16, 19, 20, 24, 36, 50] {
        let size = Size::of(100, rows);
        let state = opened(&a, Tab::Subagents);
        let height = activity::height(&a, &state, rows);
        assert_eq!(height, size.act_h(), "{rows} rows: the height of the table");
        let buf = panel(&a, &state, 100, rows);
        let lines = trimmed_rows(&buf);
        let pad = usize::from(size.act_pad());
        assert_eq!(lines.len(), usize::from(height), "{rows} rows");
        assert!(lines[..pad].iter().all(String::is_empty), "{rows} rows: padding above: {lines:?}");
        assert!(lines[lines.len() - pad..].iter().all(String::is_empty), "{rows} rows: padding below: {lines:?}");
        assert_eq!(col_of(&lines[pad], "Subagents"), space::TEXT, "{rows} rows: the tabs start in the text column: {lines:?}");
        assert!(lines[lines.len() - 1 - pad].contains("enter"), "{rows} rows: the keys stand in the last row: {lines:?}");
        for y in [0, pad, lines.len() - 1 - pad, lines.len() - 1] {
            let y = u16::try_from(y).expect("a small row");
            assert!((0..100).all(|x| buf[(x, y)].bg == bg(Token::Raised)), "{rows} rows: the ground of row {y} runs edge to edge");
        }
    }
}

#[test]
fn esc_at_the_right_edge() {
    let mut a = app();
    start_agent(&mut a, "worker-1");
    start_agent(&mut a, "worker-2");
    let running = marks::mark(Mark::Running, false);
    for width in [106u16, 160, 240] {
        let size = Size::of(width, 40);
        let state = opened(&a, Tab::Subagents);
        let buf = panel(&a, &state, width, 40);
        let lines = trimmed_rows(&buf);
        let pad = usize::from(size.act_pad());
        let head = &lines[pad];
        assert!(head.ends_with("esc"), "{width}: {head:?}");
        assert_eq!(width_of(head), usize::from(width - space::ACT_ESC), "{width}: esc ends three columns before the edge: {head:?}");
        let y = u16::try_from(pad).expect("a small row");
        let (open, other) = (col_of(head, "Subagents"), col_of(head, "Shell"));
        assert_eq!(buf[(open, y)].fg, fg(Token::Path), "{width}: the open tab is cyan");
        assert_eq!(buf[(other, y)].fg, fg(Token::Dim), "{width}: the other tabs are dim");
        // the first list row is chosen: bar, tint, mark and text by the table
        let first = y + 2;
        let row = &lines[usize::from(first)];
        assert_eq!(buf[(space::BAR, first)].symbol(), "\u{2503}", "{width}: the bar stands in its column: {row:?}");
        assert!((0..width).all(|x| buf[(x, first)].bg == bg(Token::Select)), "{width}: the tint runs over the full width");
        assert_eq!(buf[(space::MARK, first)].symbol(), running.0, "{width}: the mark stands in the mark column");
        assert_eq!(buf[(space::MARK, first)].fg, fg(running.1), "{width}: running is purple");
        assert_eq!(col_of(row, "worker-1"), space::TEXT, "{width}: the text starts in the text column: {row:?}");
        let end = usize::from(width - space::GAP_R).min(usize::from(space::TEXT + space::ACT_ROW));
        assert_eq!(width_of(row), end, "{width}: the row is at most as wide as the prose: {row:?}");
        let second = &lines[usize::from(first) + 1];
        assert_eq!(width_of(second), end, "{width}: the next row ends in the same column: {second:?}");
        assert_eq!(buf[(space::BAR, first + 1)].symbol(), " ", "{width}: only the chosen row has the bar");
        assert!((0..width).all(|x| buf[(x, first + 1)].bg == bg(Token::Raised)), "{width}: the other rows stand on the panel");
    }
}

fn has_time(row: &str) -> bool {
    let chars: Vec<char> = row.chars().collect();
    chars.windows(2).any(|w| w[0].is_ascii_digit() && w[1] == 's')
}

#[test]
fn job_words() {
    let mut a = app();
    let now = now_ms();
    put_job(&mut a, job(1, "make lint", JobState::Done { exit: 0 }, now - 90_000));
    put_job(&mut a, job(2, "make test", JobState::Done { exit: 1 }, now - 80_000));
    put_job(&mut a, job(3, "tail -f log", JobState::Killed, now - 70_000));
    put_job(&mut a, job(4, "slow build", JobState::TimedOut, now - 60_000));
    put_job(&mut a, job(5, "sleep 60", JobState::Running, now - 12_000));
    let want = [
        ("sleep 60", 5, "running", Mark::Running),
        ("make lint", 1, "exit 0", Mark::Chosen),
        ("make test", 2, "exit 1", Mark::Failed),
        ("tail -f log", 3, "stopped by you", Mark::Stopped),
        ("slow build", 4, "ran out of time", Mark::Failed),
    ];
    let state = opened(&a, Tab::Shell);
    let buf = panel(&a, &state, 100, 50);
    let lines = trimmed_rows(&buf);
    for (command, _, words, mark) in want {
        let y = lines.iter().position(|r| r.contains(command)).unwrap_or_else(|| panic!("no row for {command}: {lines:?}"));
        let row = &lines[y];
        assert!(row.contains(words), "{command}: the row says {words:?}: {row:?}");
        let y = u16::try_from(y).expect("a small row");
        let (glyph, token) = marks::mark(mark, false);
        assert_eq!(buf[(space::MARK, y)].symbol(), glyph, "{command}: the mark of the table");
        assert_eq!(buf[(space::MARK, y)].fg, fg(token), "{command}: the colour of the mark");
        if words == "running" {
            assert!(has_time(&row[row.find(words).unwrap_or_default()..]), "{command}: running comes with its time: {row:?}");
        }
        if words == "exit 1" {
            assert_eq!(buf[(col_of(row, words), y)].fg, fg(Token::Err), "exit 1 is red");
        }
    }
    // the output view has the same words in its head
    for (command, id, words, _) in want {
        let mut open = opened(&a, Tab::Shell);
        open.output = Some(JobId(id));
        let rows = trimmed_rows(&panel(&a, &open, 100, 50));
        let head = rows.iter().find(|r| r.contains(command)).unwrap_or_else(|| panic!("no head for {command}: {rows:?}"));
        assert!(head.contains(words), "{command}: the head says {words:?}: {head:?}");
    }
}

fn starts_another(key: &ActivityKey) -> bool {
    match key {
        ActivityKey::Do(Action::Slash(name)) => name.starts_with("orchestrator"),
        ActivityKey::Ops(ops) => ops.iter().any(|op| matches!(op, Op::SlashCommand { name, .. } if name == "orchestrator")),
        _ => false,
    }
}

fn clock_left(row: &str) -> Option<usize> {
    let at = row.find(" left")?;
    let word = row[..at].rsplit(' ').next()?;
    let (minutes, seconds) = word.split_once(':')?;
    let ok = !minutes.is_empty() && minutes.chars().all(|c| c.is_ascii_digit()) && seconds.len() == 2 && seconds.chars().all(|c| c.is_ascii_digit());
    ok.then(|| at - word.len())
}

#[test]
fn sessions_rows() {
    let mut a = app();
    a.on_event(&Event::Orchestrators {
        list: vec![orchestrator(1, OrchestratorState::Working), orchestrator(2, OrchestratorState::Verifying)],
        current: AgentId::from("orchestrator-1"),
    });
    let mut state = opened(&a, Tab::Sessions);
    let buf = panel(&a, &state, 100, 40);
    let lines = trimmed_rows(&buf);
    let at = |probe: &str| lines.iter().position(|r| r.contains(probe)).unwrap_or_else(|| panic!("no row holds {probe:?}: {lines:?}"));
    let (current, other, plus) = (at("working"), at("verifying"), at("Start another session"));
    let row = |y: usize| u16::try_from(y).expect("a small row");
    let chosen = marks::mark(Mark::Chosen, false);
    assert_eq!(buf[(space::MARK, row(current))].symbol(), chosen.0, "the current session is marked in the mark column: {lines:?}");
    assert_eq!(buf[(space::MARK, row(current))].fg, fg(chosen.1), "the mark is green");
    assert_ne!(buf[(space::MARK, row(other))].symbol(), chosen.0, "the other session is not: {lines:?}");
    assert!(lines[current].contains('1') && lines[other].contains('2'), "the numbers: {lines:?}");
    assert!(current < other && other < plus, "the last row starts another session: {lines:?}");
    let keys = lines.len() - 1 - usize::from(Size::of(100, 40).act_pad());
    assert!(lines[plus + 1..keys].iter().all(String::is_empty), "nothing stands under it but the keys: {lines:?}");
    let plus_mark = marks::mark(Mark::Plus, false);
    assert_eq!(buf[(space::MARK, row(plus))].symbol(), plus_mark.0, "the plus stands in the mark column");
    assert_eq!(buf[(space::MARK, row(plus))].fg, fg(plus_mark.1), "the plus is cyan");
    assert_eq!(col_of(&lines[plus], "Start another session"), space::TEXT, "{lines:?}");
    state.cursor = 2;
    assert!(starts_another(&state.on_key(&a, key(KeyCode::Enter))), "enter on the last row sends the command that starts another session");
    state.cursor = 1;
    assert_eq!(
        state.on_key(&a, key(KeyCode::Enter)),
        ActivityKey::Ops(vec![Op::SwitchOrchestrator { agent: AgentId::from("orchestrator-2") }]),
        "a session row switches"
    );

    // a helper with a question shows the time left in yellow
    let mut asked = app();
    start_agent(&mut asked, "worker-1");
    asked.on_event(&Event::AgentMessage {
        message: MessageInfo {
            id: 1,
            from: AgentId::from("worker-1"),
            to: "orchestrator".into(),
            kind: MessageKind::Question,
            task: None,
            subject: "choose a file".into(),
            blocking: true,
            status: MessageStatus::Open,
            decision: None,
            decided_by: None,
            default_applied: false,
            due_ms: Some(i64::try_from(now_ms()).expect("a small time") + 125_000),
        },
    });
    let state = opened(&asked, Tab::Subagents);
    let buf = panel(&asked, &state, 100, 40);
    let lines = trimmed_rows(&buf);
    let y = lines.iter().position(|r| r.contains("choose a file")).unwrap_or_else(|| panic!("the question shows: {lines:?}"));
    let at = clock_left(&lines[y]).unwrap_or_else(|| panic!("the time left shows as m:ss left: {:?}", lines[y]));
    let x = u16::try_from(width_of(&lines[y][..at])).expect("a small column");
    assert_eq!(buf[(x, u16::try_from(y).expect("a small row"))].fg, fg(Token::Warn), "the time left is yellow");
}

#[test]
fn empty_tabs() {
    let a = app();
    for width in [60u16, 100] {
        for (tab, words) in [(Tab::Subagents, "No subagents"), (Tab::Shell, "No shell commands")] {
            let state = opened(&a, tab);
            let lines = trimmed_rows(&panel(&a, &state, width, 24));
            let size = Size::of(width, 24);
            let pad = usize::from(size.act_pad());
            let inner = &lines[pad + 1..lines.len() - 1 - pad];
            let notes: Vec<&String> = inner.iter().filter(|r| !r.is_empty() && !r.contains("Open a terminal")).collect();
            assert_eq!(notes.len(), 1, "{tab:?} at {width}: one row says what would stand here: {lines:?}");
            assert!(notes[0].contains(words), "{tab:?} at {width}: {:?}", notes[0]);
            let how = notes[0].contains('/') || notes[0].contains('!') || notes[0].contains("ask");
            assert!(how, "{tab:?} at {width}: the row says how to start it: {:?}", notes[0]);
            assert_eq!(col_of(notes[0], words), space::TEXT, "{tab:?} at {width}: the note starts in the text column");
        }
    }
}
