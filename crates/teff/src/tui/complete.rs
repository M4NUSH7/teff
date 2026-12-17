//! `/` completion: while the input is a command name being typed, the live area lists the
//! matching rows from the last `CommandList` (commands, then skills, agents and settings after
//! three characters); after a primary and a separator, its children; after the name and a space, a
//! command's first-argument options.

use ratatui::style::{Color, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::commands::settings_index;
use teff_core::protocol::{CommandInfo, CommandKind};

use super::overlay;
use super::palette;
use super::theme::Token;
use crate::transcript::Style;

/// Typed characters before skills, agents and settings join the list, and the rows each group may take.
const GATE: usize = 3;
const GROUP_MAX: usize = 10;
/// The width `lines` cuts a summary to when the caller gives none.
const FIT: usize = 100;
/// The rows the full-screen list shows before the `+N more` row.
const FULL_MAX: usize = 10;
/// The terminal rows from which the full-screen list has a blank row above and below.
const FULL_PAD_FROM: u16 = 24;

/// Which part of the list a row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Commands,
    Skills,
    // [SOT:commands:agent-row] an agent row is `/{name}`, gated like a skill.
    Agents,
    Settings,
}

/// One entry of the list. A header row has an empty `run` and is never selectable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// As shown: `/model`, `/session new`, `/skill-name`, `Settings: Judge model`.
    pub label: String,
    pub summary: String,
    /// What Tab puts in the input.
    pub insert: String,
    /// What Enter sends.
    pub run: String,
    pub group: Group,
}

impl Hit {
    /// What Tab puts in the input.
    pub fn completion(&self) -> String {
        self.insert.clone()
    }

    fn selectable(&self) -> bool {
        !self.run.is_empty()
    }

    fn header(title: &str, group: Group) -> Self {
        Self {
            label: title.to_owned(),
            summary: String::new(),
            insert: String::new(),
            run: String::new(),
            group,
        }
    }
}

/// The command `name` names: exactly, else the one whose name starts with it.
fn command<'a>(commands: &'a [CommandInfo], name: &str) -> Option<&'a CommandInfo> {
    let pool = || commands.iter().filter(|c| c.kind == CommandKind::Command);
    if let Some(exact) = pool().find(|c| c.name == name) {
        return Some(exact);
    }
    let mut fits = pool().filter(|c| !c.hidden && c.name.starts_with(name));
    match (fits.next(), fits.next()) {
        (Some(one), None) if !name.is_empty() => Some(one),
        _ => None,
    }
}

/// What Enter does with the input: send this text.
#[derive(Debug, PartialEq, Eq)]
pub enum Enter {
    Send(String),
}

// [SOT:popup:enter] a highlighted row runs (row 0 too); an exact name, or text after one, is sent
// as typed; a trailing space leaves it off; with no list the typed text is sent.
pub fn enter(commands: &[CommandInfo], input: &str, selected: usize) -> Enter {
    let found = matches(commands, input);
    let rows: Vec<&Hit> = found.iter().filter(|h| h.selectable()).collect();
    let chosen = |at: usize| rows.get(at.min(rows.len().saturating_sub(1))).map(|h| h.run.clone());
    if selected > 0
        && let Some(run) = chosen(selected)
    {
        return Enter::Send(run);
    }
    let Some(typed) = input.strip_prefix('/') else {
        return Enter::Send(input.to_owned());
    };
    let bare = typed.trim_end();
    if bare.len() != typed.len() && complete_name(commands, bare) {
        return Enter::Send(format!("/{bare}"));
    }
    if complete_name(commands, typed) {
        return Enter::Send(input.to_owned());
    }
    Enter::Send(chosen(0).unwrap_or_else(|| input.to_owned()))
}

/// Whether the typed text (without the `/`) is a whole name, or has text after one: a command, an
/// old name, a skill, an agent, or a child in any of its three spellings.
fn complete_name(commands: &[CommandInfo], typed: &str) -> bool {
    let (name, rest) = typed.split_once(char::is_whitespace).unwrap_or((typed, ""));
    if name.is_empty() {
        return false;
    }
    let lower = name.to_lowercase();
    let named = commands.iter().any(|c| {
        matches!(c.kind, CommandKind::Command | CommandKind::Skill | CommandKind::Agent)
            && c.name.to_lowercase() == lower
    });
    let child = rest.is_empty()
        && commands.iter().any(|c| {
            c.kind == CommandKind::Child
                && c.parent.as_deref().is_some_and(|p| {
                    let n = c.name.to_lowercase();
                    let p = p.to_lowercase();
                    [' ', '-', ':'].iter().any(|s| lower == format!("{p}{s}{n}"))
                })
        });
    named || child
}

/// The command a typed `name` and `args` run, for the front end's own bookkeeping: the primary
/// word, or the child it names (`/session new`, `/session-new`, `/session:new`), resolved through
/// the same rows and old names the list uses.
pub fn target(commands: &[CommandInfo], name: &str, args: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let first_arg = args.split_whitespace().next().unwrap_or("").to_lowercase();
    // a child by separator, then by the first argument
    for c in commands.iter().filter(|c| c.kind == CommandKind::Child) {
        let Some(p) = c.parent.as_deref() else { continue };
        let (p, n) = (p.to_lowercase(), c.name.to_lowercase());
        let split = [' ', '-', ':'].iter().any(|s| lower == format!("{p}{s}{n}"));
        if split || (lower == p && first_arg == n) {
            return Some(run_name(&format!("{p} {n}")));
        }
    }
    // an old name runs what it maps to
    let hidden = commands.iter().find(|c| c.hidden && c.name.to_lowercase() == lower);
    if let Some(canonical) = hidden.and_then(|c| c.canonical.as_deref()) {
        return Some(run_name(canonical));
    }
    command(commands, name).map(|c| c.name.clone())
}

/// The word that runs `canonical` (`session new` runs `new`, `agents reply` runs `reply`, a
/// primary runs itself): a child's own name, so the app's checks read the same word.
fn run_name(canonical: &str) -> String {
    canonical.rsplit(' ').next().unwrap_or(canonical).to_owned()
}

/// One row that can be listed, with the names a typed text is tried against.
struct Cand {
    hit: Hit,
    /// Name prefixes (tier a).
    names: Vec<String>,
    /// Text whose words are tried (tier b): child names, old names, the summary.
    words: Vec<String>,
    keywords: Vec<String>,
    summary: String,
    /// Names the fuzzy tier looks at; empty where the tier does not apply.
    fuzzy: Vec<String>,
}

fn command_hit(label: String, summary: &str) -> Hit {
    Hit {
        insert: format!("{label} "),
        run: label.clone(),
        label,
        summary: summary.to_owned(),
        group: Group::Commands,
    }
}

fn lowered(items: &[String]) -> Vec<String> {
    items.iter().map(|k| k.to_lowercase()).collect()
}

/// A child row as a candidate; its name is not a prefix target unless the caller says so.
fn child_cand(c: &CommandInfo, parent: &str) -> Cand {
    let name = c.name.to_lowercase();
    Cand {
        hit: command_hit(format!("/{parent} {}", c.name), &c.summary),
        names: Vec::new(),
        words: vec![name.clone(), c.summary.clone()],
        keywords: lowered(&c.keywords),
        summary: c.summary.to_lowercase(),
        fuzzy: vec![name],
    }
}

/// The command rows (primaries, children, old names) as candidates, in server order.
fn command_cands(commands: &[CommandInfo]) -> Vec<Cand> {
    let mut cands: Vec<Cand> = Vec::new();
    let mut by_label: Vec<String> = Vec::new();
    for c in commands {
        let cand = match c.kind {
            CommandKind::Command if !c.hidden => {
                let name = c.name.to_lowercase();
                Cand {
                    hit: command_hit(format!("/{}", c.name), &c.summary),
                    names: vec![name.clone()],
                    words: vec![c.summary.clone()],
                    keywords: lowered(&c.keywords),
                    summary: c.summary.to_lowercase(),
                    fuzzy: vec![name],
                }
            }
            CommandKind::Child if c.parent.is_some() => {
                // a child is a row only for an old name that maps to it
                let mut cand = child_cand(c, c.parent.as_deref().unwrap_or_default());
                cand.words.clear();
                cand.keywords.clear();
                cand.summary.clear();
                cand.fuzzy.clear();
                cand
            }
            _ => continue,
        };
        by_label.push(cand.hit.label.trim_start_matches('/').to_owned());
        cands.push(cand);
    }
    for c in commands.iter().filter(|c| c.kind == CommandKind::Command && c.hidden) {
        let name = c.name.to_lowercase();
        let at = c
            .canonical
            .as_deref()
            .and_then(|canon| by_label.iter().position(|l| l == canon));
        match at {
            Some(i) => {
                cands[i].names.push(name.clone());
                cands[i].words.push(name.clone());
                cands[i].fuzzy.push(name);
            }
            None => cands.push(Cand {
                hit: command_hit(format!("/{}", c.name), &c.summary),
                names: vec![name.clone()],
                words: vec![name.clone(), c.summary.clone()],
                keywords: lowered(&c.keywords),
                summary: c.summary.to_lowercase(),
                fuzzy: vec![name],
            }),
        }
    }
    cands
}

/// The skill, agent and setting rows of one kind as candidates, in server order.
fn extra_cands(commands: &[CommandInfo], kind: CommandKind) -> Vec<Cand> {
    commands
        .iter()
        .filter(|c| c.kind == kind && !c.hidden)
        .map(|c| {
            let name = c.name.to_lowercase();
            if kind == CommandKind::Setting {
                let title = settings_index::title(&c.name);
                Cand {
                    hit: Hit {
                        label: format!("Settings: {title}"),
                        summary: c.summary.clone(),
                        insert: format!("/settings {} ", c.name),
                        run: format!("/settings {}", c.name),
                        group: Group::Settings,
                    },
                    names: vec![name.clone(), title.to_lowercase()],
                    words: vec![name, title],
                    keywords: lowered(&c.keywords),
                    summary: c.summary.to_lowercase(),
                    fuzzy: Vec::new(),
                }
            } else {
                let group = if kind == CommandKind::Agent { Group::Agents } else { Group::Skills };
                Cand {
                    hit: Hit { group, ..command_hit(format!("/{}", c.name), &c.summary) },
                    names: vec![name.clone()],
                    words: vec![name, c.summary.clone()],
                    keywords: lowered(&c.keywords),
                    summary: c.summary.to_lowercase(),
                    fuzzy: Vec::new(),
                }
            }
        })
        .collect()
}

/// Whether `typed` starts a word of `text` (a word starts after any character that is not a
/// letter or digit).
fn word_start(text: &str, typed: &str) -> bool {
    let lower = text.to_lowercase();
    let mut at_start = true;
    for (i, ch) in lower.char_indices() {
        if at_start && lower[i..].starts_with(typed) {
            return true;
        }
        at_start = !ch.is_alphanumeric();
    }
    false
}

/// Whether the letters of `typed` occur in order in `name`.
fn fuzzy(name: &str, typed: &str) -> bool {
    let mut letters = typed.chars();
    let mut want = letters.next();
    for ch in name.chars() {
        if want == Some(ch) {
            want = letters.next();
        }
    }
    want.is_none()
}

/// The tier of a candidate for the typed text, 0 (name prefix) to 4 (fuzzy); `None` for no match.
fn tier(c: &Cand, typed: &str, fuzzy_on: bool) -> Option<usize> {
    if c.names.iter().any(|n| n.starts_with(typed)) {
        Some(0)
    } else if c.words.iter().any(|w| word_start(w, typed)) {
        Some(1)
    } else if c.keywords.iter().any(|k| k.starts_with(typed)) {
        Some(2)
    } else if c.summary.contains(typed) {
        Some(3)
    } else if fuzzy_on && typed.chars().count() >= GATE && c.fuzzy.iter().any(|n| fuzzy(n, typed)) {
        Some(4)
    } else {
        None
    }
}

/// The candidates `typed` selects: by tier, a row once, server order inside a tier.
fn select(cands: Vec<Cand>, typed: &str, fuzzy_on: bool) -> Vec<Hit> {
    let mut tiered: Vec<(usize, Hit)> =
        cands.into_iter().filter_map(|c| tier(&c, typed, fuzzy_on).map(|t| (t, c.hit))).collect();
    tiered.sort_by_key(|(t, _)| *t);
    tiered.into_iter().map(|(_, h)| h).collect()
}

// [SOT:popup:match] the list for the typed text: bare `/` is the visible primaries, text is
// matched in tiers, a primary and a separator list its children and arguments, a command and a
// space its first-argument options.
pub fn matches(commands: &[CommandInfo], input: &str) -> Vec<Hit> {
    let Some(typed) = input.strip_prefix('/') else {
        return Vec::new();
    };
    let typed = typed.to_lowercase();
    if typed.is_empty() {
        return commands
            .iter()
            .filter(|c| c.kind == CommandKind::Command && !c.hidden)
            .map(|c| command_hit(format!("/{}", c.name), &c.summary))
            .collect();
    }
    if let Some(kids) = children(commands, &typed)
        && (!kids.is_empty() || typed.contains(' '))
    {
        return kids;
    }
    if let Some((name, rest)) = typed.split_once(' ') {
        if name.contains(char::is_whitespace) || rest.contains(char::is_whitespace) {
            return Vec::new();
        }
        return arguments(commands, name, rest);
    }
    if typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let mut found = select(command_cands(commands), &typed, true);
    // a whole old name of a listed command shows itself, under that command's summary
    let whole = commands
        .iter()
        .find(|c| c.kind == CommandKind::Command && c.hidden && c.name.to_lowercase() == typed)
        .and_then(|c| {
            let canon = c.canonical.as_deref()?;
            let named =
                commands.iter().find(|p| p.kind == CommandKind::Command && !p.hidden && p.name == canon)?;
            Some(command_hit(format!("/{}", c.name), &named.summary))
        });
    if let Some(row) = whole {
        found.insert(0, row);
    }
    // [SOT:popup:gate] skills, agents and settings only after three typed characters, ten rows each
    if typed.chars().count() >= GATE {
        for (title, kind) in [
            ("Skills", CommandKind::Skill),
            ("Agents", CommandKind::Agent),
            ("Settings", CommandKind::Setting),
        ] {
            let mut rows = select(extra_cands(commands, kind), &typed, false);
            rows.truncate(GROUP_MAX);
            if !rows.is_empty() {
                let group = rows[0].group;
                found.push(Hit::header(title, group));
                found.extend(rows);
            }
        }
    }
    found
}

/// The children of the primary the text starts with (`session `, `session-`, `session:`) followed by
/// its arguments, or the arguments of the child the text names; filtered by the text after the
/// separator. `None` when no command with children starts the text.
fn children(commands: &[CommandInfo], typed: &str) -> Option<Vec<Hit>> {
    let primary = commands
        .iter()
        .filter(|c| c.kind == CommandKind::Command)
        .filter(|c| {
            let name = c.name.to_lowercase();
            typed.strip_prefix(&name).is_some_and(|r| r.starts_with([' ', '-', ':']))
                && commands.iter().any(|k| k.kind == CommandKind::Child && k.parent.as_deref() == Some(&c.name))
        })
        .max_by_key(|c| c.name.len())?;
    let rest = &typed[primary.name.len() + 1..];
    if let Some((child, after)) = rest.split_once(char::is_whitespace) {
        let kid = commands.iter().find(|c| {
            c.kind == CommandKind::Child
                && c.parent.as_deref() == Some(&primary.name)
                && c.name.to_lowercase() == child
        });
        return Some(match kid {
            Some(k) => {
                let head = format!("/{} {}", primary.name, k.name);
                arguments_of(k, &head, after)
            }
            None => Vec::new(),
        });
    }
    let cands: Vec<Cand> = commands
        .iter()
        .filter(|c| c.kind == CommandKind::Child && c.parent.as_deref() == Some(&primary.name))
        .map(|c| Cand { names: vec![c.name.to_lowercase()], ..child_cand(c, &primary.name) })
        .collect();
    let mut rows = select(cands, rest, true);
    rows.extend(arguments_of(primary, &format!("/{}", primary.name), rest));
    Some(rows)
}

/// The first-argument options of the command `name` names that start with `rest`.
fn arguments(commands: &[CommandInfo], name: &str, rest: &str) -> Vec<Hit> {
    let Some(c) = command(commands, name) else {
        return Vec::new();
    };
    arguments_of(c, &format!("/{}", c.name), rest)
}

/// The first-argument rows of `c` that start with `rest`, each with its note and `head` in front.
fn arguments_of(c: &CommandInfo, head: &str, rest: &str) -> Vec<Hit> {
    c.args
        .iter()
        .enumerate()
        .filter(|(_, a)| a.to_lowercase().starts_with(rest))
        .map(|(i, a)| {
            let note = c.arg_notes.get(i).map_or("", String::as_str);
            command_hit(format!("{head} {a}"), note)
        })
        .collect()
}

/// How many rows of the list can be chosen; header rows are not counted.
pub fn choices(commands: &[CommandInfo], input: &str) -> usize {
    matches(commands, input).iter().filter(|h| h.selectable()).count()
}

/// The `n`th selectable entry, `n` clamped to the list; header rows are skipped.
pub fn selected(commands: &[CommandInfo], input: &str, selected: usize) -> Option<Hit> {
    let mut rows: Vec<Hit> = matches(commands, input).into_iter().filter(Hit::selectable).collect();
    if rows.is_empty() {
        return None;
    }
    let at = selected.min(rows.len() - 1);
    Some(rows.swap_remove(at))
}

/// What Tab puts in the input for the selected match.
pub fn completion(commands: &[CommandInfo], input: &str, selected: usize) -> Option<String> {
    self::selected(commands, input, selected).map(|h| h.completion())
}

/// The first row of the window of `visible` rows that shows `selected`.
fn top(selected: usize, len: usize, visible: usize) -> usize {
    if len <= visible {
        0
    } else {
        selected.saturating_sub(visible - 1).min(len - visible)
    }
}

/// One row of the drawn list.
enum Row<'a> {
    Hit(&'a Hit, bool),
    Dim(String),
}

/// The list as live-area rows, `visible` at most (the rows the view has room for, ADR 0008
/// A.8), scrolled to the selection; the selected one is `Reverse`.
pub fn lines(
    commands: &[CommandInfo],
    input: &str,
    selected: usize,
    visible: usize,
) -> Vec<RLine<'static>> {
    lines_fit(commands, input, selected, visible, FIT)
}

/// The commands of the full-screen `/` list, one row per command, no agent or skill rows.
#[cfg_attr(not(test), allow(dead_code))]
pub fn commands_only(commands: &[CommandInfo], input: &str) -> Vec<Hit> {
    matches(commands, input)
}

/// The list for the full screen on `Panel`, `width` columns wide, on a terminal of `rows` rows:
/// ten rows at most, then `+N more`, with a blank row above and below from `FULL_PAD_FROM` rows.
pub fn lines_full(commands: &[CommandInfo], input: &str, selected: usize, width: u16, rows: u16) -> Vec<RLine<'static>> {
    let found = matches(commands, input);
    let hits: Vec<&Hit> = found.iter().filter(|h| h.selectable()).collect();
    if hits.is_empty() {
        return Vec::new();
    }
    let at = selected.min(hits.len() - 1);
    let bg = palette::surface(Token::Panel);
    let first = top(at, hits.len(), FULL_MAX);
    let mut lines: Vec<RLine<'static>> = hits
        .iter()
        .enumerate()
        .skip(first)
        .take(FULL_MAX)
        .map(|(i, hit)| {
            let chosen = i == at;
            let text = if chosen && more_below(commands, hit) {
                "space: more".to_owned()
            } else {
                hit.summary.clone()
            };
            let right = if text.is_empty() {
                Vec::new()
            } else {
                vec![RSpan::styled(text, palette::style(Style::Dim))]
            };
            let mut line = overlay::row(vec![RSpan::raw(hit.label.clone())], right, width, chosen);
            for span in &mut line.spans {
                if let Some(bg) = bg {
                    span.style = span.style.bg(bg);
                }
            }
            if chosen {
                let pick = palette::selected();
                for span in &mut line.spans {
                    span.style = span.style.patch(pick);
                }
            }
            line
        })
        .collect();
    let more = hits.len().saturating_sub(FULL_MAX);
    if more > 0 {
        lines.push(panel_row(format!(" +{more} more"), bg));
    }
    if rows >= FULL_PAD_FROM {
        lines.insert(0, panel_row(" ".repeat(usize::from(width)), bg));
        lines.push(panel_row(" ".repeat(usize::from(width)), bg));
    }
    lines
}

/// One row of the panel's own background.
fn panel_row(text: String, bg: Option<Color>) -> RLine<'static> {
    let style = match bg {
        Some(bg) => RStyle::default().bg(bg),
        None => RStyle::default(),
    };
    RLine::from(RSpan::styled(text, style))
}

/// True for the row of a command that takes an argument or has children: a space lists more.
fn more_below(commands: &[CommandInfo], hit: &Hit) -> bool {
    let name = hit.label.trim_start_matches('/');
    commands.iter().any(|c| {
        c.kind == CommandKind::Command
            && !c.hidden
            && c.name == name
            && (!c.args.is_empty()
                || commands.iter().any(|k| k.kind == CommandKind::Child && k.parent.as_deref() == Some(&c.name)))
    })
}

/// [`lines`] with every row cut to `width` columns (a summary ends in `…`).
pub fn lines_fit(
    commands: &[CommandInfo],
    input: &str,
    selected: usize,
    visible: usize,
    width: usize,
) -> Vec<RLine<'static>> {
    let visible = visible.max(1);
    let found = matches(commands, input);
    let choices = found.iter().filter(|h| h.selectable()).count();
    let selected = selected.min(choices.saturating_sub(1));
    let label_width =
        found.iter().filter(|h| h.selectable()).map(|h| h.label.chars().count()).max().unwrap_or(0);
    let mut seen = 0;
    let mut rows: Vec<Row> = found
        .iter()
        .map(|h| {
            let chosen = h.selectable() && seen == selected;
            seen += usize::from(h.selectable());
            Row::Hit(h, chosen)
        })
        .collect();
    let whole = input.strip_prefix('/').is_some_and(|typed| complete_name(commands, typed));
    if choices > 1 && !whole {
        rows.push(Row::Dim(format!("{choices} matches: Up and Down choose, Enter runs")));
    }
    let at = rows.iter().position(|r| matches!(r, Row::Hit(_, true))).unwrap_or(0);
    let (from, to, more) = window(at, rows.len(), visible);
    let mut out: Vec<RLine<'static>> =
        rows[from..to].iter().map(|r| draw(r, label_width, width)).collect();
    if more > 0 {
        out.push(dim(format!(" +{more} more"), width));
    }
    out
}

/// The rows `from..to` to show of `len`, and how many more lie below; one of the `visible` rows
/// is the `+N more` row when rows remain.
fn window(at: usize, len: usize, visible: usize) -> (usize, usize, usize) {
    if len <= visible {
        return (0, len, 0);
    }
    if visible < 2 {
        return (at, at + 1, 0);
    }
    let from = top(at, len, visible - 1);
    if from + visible > len {
        return (len - visible, len, 0);
    }
    let more = len - (from + visible - 1);
    // one row left is shown itself: `+1 more` would take the same room
    if more == 1 {
        return (from, len, 0);
    }
    (from, from + visible - 1, more)
}

fn draw(row: &Row, label_width: usize, width: usize) -> RLine<'static> {
    match row {
        Row::Dim(text) => dim(format!(" {text}"), width),
        Row::Hit(h, _) if !h.selectable() => dim(format!(" {}", h.label), width),
        Row::Hit(h, chosen) => {
            let style = if *chosen { Style::Reverse } else { Style::Plain };
            let head = format!(" {:<label_width$}", h.label);
            let room = width.saturating_sub(head.chars().count() + 2);
            let text = if h.summary.is_empty() {
                head
            } else {
                format!("{head}  {}", fit(&h.summary, room))
            };
            RLine::from(RSpan::styled(fit(text.trim_end(), width), palette::style(style)))
        }
    }
}

fn dim(text: String, width: usize) -> RLine<'static> {
    RLine::from(RSpan::styled(fit(&text, width), palette::style(Style::Dim)))
}

/// `text` cut to `width` columns, with `…` where it was cut.
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let keep: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{keep}\u{2026}")
}
