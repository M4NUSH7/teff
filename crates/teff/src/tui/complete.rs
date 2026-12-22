//! `/` completion: while the input is a command name being typed, the live area lists the
//! matching rows from the last `CommandList` (commands, then skills, agents and settings after
//! three characters); after a primary and a separator, its children; after the name and a space, a
//! command's first-argument options.

use ratatui::style::Color;
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::commands::settings_groups::GROUPS;
use teff_core::commands::settings_index;
use teff_core::protocol::{CommandInfo, CommandKind};

use super::palette;
use super::parts;
use super::space::{self, Size};
use super::theme::Token;
use super::view::width_of;
#[cfg(test)]
use crate::transcript::Style;

/// Typed characters before skills, agents and settings join the list, and the rows each group may take.
const GATE: usize = 3;
const GROUP_MAX: usize = 10;
/// The width `lines` cuts a summary to when the caller gives none.
#[cfg(test)]
const FIT: usize = 100;
/// The tiers a text of any length may reach.
const ALL_TIERS: usize = usize::MAX;
/// The tiers a text under `GATE` characters may reach: a name, a word of it, a keyword.
const NAME_TIERS: usize = 2;
/// The hint of the chosen row that has children or arguments.
const SPACE_MORE: &str = "space: more";
/// The most rows of hints (a setting, a skill, an agent, a model) after the commands.
const HINT_MAX: usize = 3;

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
    enter_in(commands, &matches(commands, input), input, selected)
}

/// [`enter`] over the list the full screen draws (`commands_only`).
pub fn enter_full(commands: &[CommandInfo], input: &str, selected: usize) -> Enter {
    enter_in(commands, &commands_only(commands, input), input, selected)
}

fn enter_in(commands: &[CommandInfo], found: &[Hit], input: &str, selected: usize) -> Enter {
    if commands.is_empty() {
        return Enter::Send(input.to_owned());
    }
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
    select_to(cands, typed, fuzzy_on, ALL_TIERS)
}

/// [`select`] with the tiers after `reach` left out.
fn select_to(cands: Vec<Cand>, typed: &str, fuzzy_on: bool, reach: usize) -> Vec<Hit> {
    let mut tiered: Vec<(usize, Hit)> = cands
        .into_iter()
        .filter_map(|c| tier(&c, typed, fuzzy_on).filter(|t| *t <= reach).map(|t| (t, c.hit)))
        .collect();
    tiered.sort_by_key(|(t, _)| *t);
    tiered.into_iter().map(|(_, h)| h).collect()
}

/// The command rows for the typed text, and whether it was matched as a name.
fn command_part(commands: &[CommandInfo], typed: &str, reach: usize) -> (Vec<Hit>, bool) {
    if typed.is_empty() {
        let rows = commands
            .iter()
            .filter(|c| c.kind == CommandKind::Command && !c.hidden)
            .map(|c| command_hit(format!("/{}", c.name), &c.summary))
            .collect();
        return (rows, false);
    }
    if let Some(kids) = children(commands, typed)
        && (!kids.is_empty() || typed.contains(' '))
    {
        return (kids, false);
    }
    if let Some((name, rest)) = typed.split_once(' ') {
        if name.contains(char::is_whitespace) || rest.contains(char::is_whitespace) {
            return (Vec::new(), false);
        }
        return (arguments(commands, name, rest), false);
    }
    if typed.contains(char::is_whitespace) {
        return (Vec::new(), false);
    }
    let mut found = select_to(command_cands(commands), typed, true, reach);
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
    (found, true)
}

// [SOT:popup:match] the list for the typed text: bare `/` is the visible primaries, text is
// matched in tiers, a primary and a separator list its children and arguments, a command and a
// space its first-argument options.
pub fn matches(commands: &[CommandInfo], input: &str) -> Vec<Hit> {
    let Some(typed) = input.strip_prefix('/') else {
        return Vec::new();
    };
    let typed = typed.to_lowercase();
    let (mut found, by_name) = command_part(commands, &typed, ALL_TIERS);
    if !by_name {
        return found;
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

/// [`choices`] over the list the full screen draws: the hits of `commands_only`.
pub fn choices_full(commands: &[CommandInfo], input: &str) -> usize {
    commands_only(commands, input).iter().filter(|h| h.selectable()).count()
}

/// The `n`th selectable entry, `n` clamped to the list; header rows are skipped.
pub fn selected(commands: &[CommandInfo], input: &str, selected: usize) -> Option<Hit> {
    chosen_of(matches(commands, input), selected)
}

fn chosen_of(found: Vec<Hit>, selected: usize) -> Option<Hit> {
    let mut rows: Vec<Hit> = found.into_iter().filter(Hit::selectable).collect();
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

/// [`completion`] over the list the full screen draws.
pub fn completion_full(commands: &[CommandInfo], input: &str, selected: usize) -> Option<String> {
    chosen_of(commands_only(commands, input), selected).map(|h| h.completion())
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
#[cfg(test)]
enum Row<'a> {
    Hit(&'a Hit, bool),
    Dim(String),
}

/// The list as live-area rows, `visible` at most (the rows the view has room for, ADR 0008
/// A.8), scrolled to the selection; the selected one is `Reverse`.
#[cfg(test)]
pub fn lines(
    commands: &[CommandInfo],
    input: &str,
    selected: usize,
    visible: usize,
) -> Vec<RLine<'static>> {
    lines_fit(commands, input, selected, visible, FIT)
}

/// The word of a hint row: `"{word}" is set there`.
fn hint_summary(word: &str) -> String {
    format!("\"{word}\" is set there")
}

/// A row of the `/` list that opens `label` with `word` as its search.
fn hint_hit(label: String, word: &str) -> Hit {
    let run = format!("{label} {word}");
    let run = match label.strip_prefix("/settings ") {
        Some(_) => format!("/settings {word}"),
        None => run,
    };
    Hit { insert: format!("{run} "), run, label, summary: hint_summary(word), group: Group::Commands }
}

/// How a word of a setting answers the typed text: 0 the whole word, 1 the start of a word.
fn word_rank(text: &str, typed: &str) -> Option<usize> {
    let words = settings_index::words(text);
    if words.iter().any(|w| w == typed) {
        Some(0)
    } else if words.iter().any(|w| w.starts_with(typed)) {
        Some(1)
    } else {
        None
    }
}

/// The settings tab that holds `key`: the last group that lists it (the first one repeats it).
fn tab_of_key(key: &str) -> Option<&'static str> {
    GROUPS.iter().rev().find(|g| g.rows.iter().any(|r| r.key == key)).map(|g| g.name)
}

// [SOT:tui:setting-hint] a word that is no command but names a setting gives one row: the settings tab that holds it
pub fn setting_hint(commands: &[CommandInfo], typed: &str) -> Option<Hit> {
    let from_rows = commands.iter().filter(|c| c.kind == CommandKind::Setting && !c.hidden).filter_map(|c| {
        let named = word_rank(&c.name, typed);
        let keyed = c.keywords.iter().filter_map(|k| word_rank(k, typed)).min();
        named.into_iter().chain(keyed).min().map(|rank| (rank, tab_of_key(&c.name)))
    });
    let from_groups = GROUPS
        .iter()
        .flat_map(|g| g.rows.iter())
        .filter_map(|r| word_rank(r.name, typed).map(|rank| (rank, tab_of_key(r.key))));
    let (_, tab) = from_rows.chain(from_groups).min_by_key(|(rank, tab)| (*rank, tab.is_none()))?;
    let tab = tab.map_or_else(|| typed.to_owned(), str::to_lowercase);
    Some(hint_hit(format!("/settings {tab}"), typed))
}

/// The hint row for a skill (`/skills`) or an agent (`/agents`) the typed text starts.
fn named_hint(commands: &[CommandInfo], typed: &str, kind: CommandKind, label: &str) -> Option<Hit> {
    let starts = |c: &CommandInfo| {
        c.name.to_lowercase().starts_with(typed) || c.keywords.iter().any(|k| k.to_lowercase().starts_with(typed))
    };
    commands.iter().any(|c| c.kind == kind && !c.hidden && starts(c)).then(|| hint_hit(label.to_owned(), typed))
}

/// The hint row for a model: a first argument of `/model` the typed text starts.
fn model_hint(commands: &[CommandInfo], typed: &str) -> Option<Hit> {
    let named = commands
        .iter()
        .filter(|c| c.kind == CommandKind::Command && c.name == "model")
        .any(|c| c.args.iter().any(|a| a.to_lowercase().starts_with(typed)));
    named.then(|| hint_hit("/model".to_owned(), typed))
}

/// The commands of the full-screen `/` list; a word of a setting, skill, agent or model gives one hint row.
pub fn commands_only(commands: &[CommandInfo], input: &str) -> Vec<Hit> {
    let Some(typed) = input.strip_prefix('/') else {
        return Vec::new();
    };
    let typed = typed.to_lowercase();
    let reach = if typed.chars().count() >= GATE { ALL_TIERS } else { NAME_TIERS };
    let (found, by_name) = command_part(commands, &typed, reach);
    let mut found: Vec<Hit> = found.into_iter().filter(|h| h.group == Group::Commands && h.selectable()).collect();
    if let Some(at) = found.iter().position(|h| h.label.trim_start_matches('/') == typed)
        && at > 0
    {
        let exact = found.remove(at);
        found.insert(0, exact);
    }
    if !by_name || typed.chars().count() < GATE {
        return found;
    }
    let settings = if found.is_empty() { setting_hint(commands, &typed) } else { None };
    let model = if found.is_empty() && settings.is_none() { model_hint(commands, &typed) } else { None };
    let hints = [
        settings,
        named_hint(commands, &typed, CommandKind::Skill, "/skills"),
        named_hint(commands, &typed, CommandKind::Agent, "/agents"),
        model,
    ];
    for hint in hints.into_iter().flatten().take(HINT_MAX) {
        if !found.iter().any(|h| h.label == hint.label) {
            found.push(hint);
        }
    }
    found
}

/// A row of the list on the ground of the panel; the chosen one on the tint.
fn ground_row(mut spans: Vec<RSpan<'static>>, width: usize, chosen: bool) -> RLine<'static> {
    let used = parts::spans_width(&spans);
    spans.push(RSpan::raw(" ".repeat(width.saturating_sub(used))));
    let bg: Option<Color> = palette::surface(Token::Panel);
    let pick = palette::selected();
    for span in &mut spans {
        if let Some(bg) = bg {
            span.style = span.style.bg(bg);
        }
        if chosen {
            span.style = span.style.patch(pick);
        }
    }
    RLine::from(spans)
}

/// The columns before the text: the bar of the chosen row, else blanks.
fn lead(chosen: bool) -> Vec<RSpan<'static>> {
    let text = usize::from(space::TEXT);
    if chosen {
        vec![
            RSpan::styled("\u{2503}", parts::style(Token::Path)),
            RSpan::raw(" ".repeat(text.saturating_sub(usize::from(space::ROW_BAR) + 1))),
        ]
    } else {
        vec![RSpan::raw(" ".repeat(text))]
    }
}

/// The rows of the whole description when its row cuts it, else none.
fn description_rows(summary: &str, room: usize, width: usize) -> Vec<String> {
    if width_of(summary) <= room {
        return Vec::new();
    }
    parts::wrap_at(summary, parts::text_width(width))
}

/// Rows of a tiny screen that do not stand above the prompt: the first row, the prompt text, the model line and the foot row.
const TINY_NOT_ABOVE: usize = 4;

/// The full-screen list as wide as the prompt: ten rows at most, `+N more`, the chosen description whole.
pub fn lines_full(commands: &[CommandInfo], input: &str, selected: usize, width: u16, rows: u16) -> Vec<RLine<'static>> {
    let hits = commands_only(commands, input);
    if hits.is_empty() {
        return Vec::new();
    }
    let size = Size::of(width, rows);
    let wide = usize::from(width);
    let at = selected.min(hits.len() - 1);
    let longest = hits.iter().map(|h| width_of(&h.label)).max().unwrap_or(0);
    let label_col = space::slash_label(longest);
    let inner = wide.saturating_sub(usize::from(space::TEXT + space::GAP_R));
    let room = inner.saturating_sub(label_col);
    let hint = RSpan::styled(SPACE_MORE, parts::style(Token::Dim));
    let chosen_room = if more_below(commands, &hits[at]) { room.saturating_sub(width_of(SPACE_MORE) + 1) } else { room };
    let describe = description_rows(&hits[at].summary, chosen_room, wide);
    let most = usize::from(space::SLASH_MAX);
    let cap = if size.tiny() {
        // the rows above the prompt, less the `+N more` row and the description of the chosen one
        usize::from(rows).saturating_sub(TINY_NOT_ABOVE + 1 + describe.len()).max(usize::from(space::MIN_LIST)).min(most)
    } else {
        most
    };
    let first = top(at, hits.len(), cap);
    let mut lines: Vec<RLine<'static>> = Vec::new();
    for (i, hit) in hits.iter().enumerate().skip(first).take(cap) {
        let chosen = i == at;
        let label = parts::cut_end(&hit.label, inner).text;
        let pad = label_col.saturating_sub(width_of(&label));
        let mut left = vec![RSpan::styled(format!("{label}{}", " ".repeat(pad)), parts::style(Token::Text))];
        let right = if chosen && more_below(commands, hit) { vec![hint.clone()] } else { Vec::new() };
        let room = if right.is_empty() { room } else { chosen_room };
        if room > 0 && !hit.summary.is_empty() {
            left.push(RSpan::styled(parts::cut_end(&hit.summary, room).text, parts::style(Token::Dim)));
        }
        let content = if right.is_empty() { left } else { parts::spread(left, right, inner) };
        let mut spans = lead(chosen);
        spans.extend(content);
        lines.push(ground_row(spans, wide, chosen));
    }
    let more = hits.len().saturating_sub(cap);
    if more > 0 {
        let mut spans = lead(false);
        spans.extend(parts::more(more).spans);
        lines.push(ground_row(spans, wide, false));
    }
    for row in describe {
        let mut spans = lead(false);
        spans.push(RSpan::styled(row, parts::style(Token::Dim)));
        lines.push(ground_row(spans, wide, false));
    }
    if size.full() {
        for _ in 0..space::PAD {
            lines.insert(0, ground_row(Vec::new(), wide, false));
            lines.push(ground_row(Vec::new(), wide, false));
        }
    }
    lines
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
#[cfg(test)]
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
#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
fn dim(text: String, width: usize) -> RLine<'static> {
    RLine::from(RSpan::styled(fit(&text, width), palette::style(Style::Dim)))
}

/// `text` cut to `width` columns, with `…` where it was cut.
#[cfg(test)]
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let keep: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{keep}\u{2026}")
}

#[cfg(test)]
mod marked_row {
    use std::time::Instant;

    use crossterm::event::KeyCode;
    use teff_core::protocol::{CommandInfo, CommandKind, Op};

    use super::{Hit, commands_only};
    use crate::tui::app::App;
    use crate::tui::tests::{app, key};

    /// Three commands (one with a child) and one setting whose keyword is `theme`.
    fn list() -> Vec<CommandInfo> {
        vec![
            CommandInfo::new("alpha", "First command"),
            CommandInfo::new("beta", "Second command"),
            CommandInfo::new("gamma", "Third command"),
            CommandInfo { kind: CommandKind::Child, parent: Some("beta".into()), ..CommandInfo::new("sub", "A child") },
            CommandInfo {
                kind: CommandKind::Setting,
                keywords: vec!["theme".into()],
                ..CommandInfo::new("general.output_style", "How long replies are")
            },
        ]
    }

    fn fresh(input: &str) -> App {
        let mut a = app();
        a.full = true;
        a.commands = list();
        a.input.insert_str(input);
        a
    }

    fn marked(input: &str, n: usize) -> App {
        let mut a = fresh(input);
        for _ in 0..n {
            a.on_key(key(KeyCode::Down), Instant::now());
        }
        a
    }

    fn rows(input: &str) -> Vec<Hit> {
        commands_only(&list(), input)
    }

    #[test]
    fn enter_and_tab_take_the_marked_row() {
        for input in ["/", "/theme"] {
            let hits = rows(input);
            assert!(!hits.is_empty(), "{input} lists rows");
            for (n, hit) in hits.iter().enumerate() {
                let run = hit.run.strip_prefix('/').unwrap_or(&hit.run);
                let (name, args) = run.split_once(' ').unwrap_or((run, ""));
                let out = marked(input, n).on_key(key(KeyCode::Enter), Instant::now());
                assert!(
                    out.ops.iter().any(|op| matches!(op, Op::SlashCommand { name: n2, args: a2 } if n2 == name && a2 == args)),
                    "{input} row {n}: Enter runs {}",
                    hit.run
                );
                let mut a = marked(input, n);
                a.on_key(key(KeyCode::Tab), Instant::now());
                assert_eq!(a.input.text(), hit.completion(), "{input} row {n}: Tab takes {}", hit.label);
            }
        }
    }
}
