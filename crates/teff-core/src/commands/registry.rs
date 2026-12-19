//! The slash-command registry: every feature registers its commands here, the engine looks
//! them up by name or alias.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};

use futures_util::future::BoxFuture;

use super::primaries::{self, Child, Primary, Route};
use super::resume::{SessionSummary, recent_sessions};
use super::screens;
use crate::engine::{CommandCx, Commands};
use crate::protocol::{CommandInfo, CommandKind, Event, MenuAct, Role};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub name: String,
    pub aliases: Vec<String>,
    /// At most 60 characters.
    pub summary: String,
    pub usage: String,
    /// Refused in subagent contexts.
    pub orchestrator_only: bool,
    /// The first-argument options the command takes, offered by `/` completion.
    pub args: Vec<String>,
    /// `/name-rest args` runs this command with `rest args` when no command is named so.
    pub dash_args: bool,
    /// What the `/` list shows the row as; `Command` unless a feature says otherwise.
    pub kind: CommandKind,
    /// False refuses every argument.
    // [SOT:cmd:takes-args] False refuses every argument.
    pub takes_args: bool,
    /// True offers `args` without refusing other words (a free-text id).
    pub free_args: bool,
}

impl CommandSpec {
    pub fn new(name: &str, summary: &str, usage: &str) -> Self {
        CommandSpec {
            name: name.into(),
            aliases: Vec::new(),
            summary: summary.into(),
            usage: usage.into(),
            orchestrator_only: true,
            args: Vec::new(),
            dash_args: false,
            kind: CommandKind::Command,
            takes_args: true,
            free_args: false,
        }
    }

    /// The same spec refusing every argument.
    pub fn no_args(mut self) -> Self {
        self.takes_args = false;
        self
    }

    /// The same spec marked as a skill row.
    pub fn skill(mut self) -> Self {
        self.kind = CommandKind::Skill;
        self
    }

    // [SOT:commands:agent-row] The same spec marked as an agent row: `/name task` starts that agent.
    pub fn agent(mut self) -> Self {
        self.kind = CommandKind::Agent;
        self
    }

    /// The same spec with `args` as its first-argument options.
    pub fn with_args(mut self, args: &[&str]) -> Self {
        self.args = args.iter().map(|a| (*a).to_string()).collect();
        self
    }

    /// The same spec offering its `args` without refusing other words.
    pub fn with_free_args(mut self) -> Self {
        self.free_args = true;
        self
    }

    /// The same spec taking a dash suffix of its name as leading arguments.
    pub fn with_dash_args(mut self) -> Self {
        self.dash_args = true;
        self
    }
}

/// Marks a routed command whose arguments are refused, so the engine leaves it to this registry.
const REFUSED: &str = "\u{1}";

// [SOT:cmd:args-refusal] True when `/name args` is refused, so a front end acts on no side effect of it.
pub fn refuses_args(name: &str, args: &str) -> bool {
    let word = args.split_whitespace().next().unwrap_or_default();
    if word.is_empty() {
        return false;
    }
    let (target, rest) = match primaries::find(name) {
        Some(p) => Registry::enter(p, args),
        None => match primaries::split(name) {
            Some((p, c)) => {
                let rest = args.trim_start();
                let words = if rest.is_empty() { c.name.to_string() } else { format!("{} {rest}", c.name) };
                Registry::enter(p, &words)
            }
            None => (name.to_string(), args.to_string()),
        },
    };
    if no_argument(&target) {
        return true;
    }
    primaries::find(&target).is_some_and(|p| refused_list(p, &rest))
}

/// True for the commands whose page row says `nothing`.
fn no_argument(name: &str) -> bool {
    matches!(name, "compact" | "handoff" | "new" | "quit")
}

/// True when a primary takes free text beyond the words of the table.
fn open_primary(p: &Primary) -> bool {
    matches!(p.name, "model" | "settings" | "agents" | "memory" | "skills" | "help" | "resume" | "rename")
}

/// The first-argument words a primary takes from the table, without user-only commands.
fn primary_words(p: &Primary) -> Vec<String> {
    let mut words: Vec<String> = p
        .children
        .iter()
        .map(|c| c.name)
        .filter(|name| !primaries::is_user_only(name))
        .map(str::to_string)
        .collect();
    if p.name == "context" {
        for tab in primaries::context_tabs() {
            if let Some(word) = tab.run.strip_prefix("context ")
                && !words.iter().any(|w| w.as_str() == word)
            {
                words.push(word.to_string());
            }
        }
    }
    words
}

/// True when `args` starts with a word the primary does not take.
fn refused_list(p: &Primary, args: &str) -> bool {
    let word = args.split_whitespace().next().unwrap_or_default();
    if word.is_empty() || open_primary(p) {
        return false;
    }
    let list = primary_words(p);
    !list.is_empty() && !list.iter().any(|a| a.as_str() == word)
}

/// The answer when `/name args` is refused, and none when it may run.
fn refusal(name: &str, command: &Arc<dyn Command>, args: &str) -> Option<String> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return None;
    }
    let primary = primaries::find(name).or_else(|| primaries::find(&command.spec().name));
    let shown = primary.map_or(command.spec().name.as_str(), |p| p.name);
    if !command.spec().takes_args {
        return Some(format!("/{shown} takes no argument. Next: send /{shown} alone."));
    }
    if command.spec().free_args {
        return None;
    }
    let (offered, allowed): (Vec<String>, Vec<String>) = match primary {
        Some(p) if open_primary(p) => (Vec::new(), Vec::new()),
        Some(p) => {
            let offered = primary_words(p);
            let mut allowed = offered.clone();
            allowed.extend(command.spec().args.iter().cloned());
            (offered, allowed)
        }
        None => {
            let args = command.spec().args.clone();
            (args.clone(), args)
        }
    };
    let word = trimmed.split_whitespace().next().unwrap_or_default();
    if offered.is_empty() || allowed.iter().any(|a| a.as_str() == word) {
        return None;
    }
    Some(format!("/{shown} does not take \"{word}\". It takes: {}.", offered.join(", ")))
}

/// One value a command offers for its first argument, with a short note.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opt {
    pub value: String,
    pub note: String,
}

pub trait Command: Send + Sync {
    fn spec(&self) -> &CommandSpec;
    /// The first-argument values offered now; by default the `args` of the spec, with no note.
    fn options(&self, _cx: &CommandCx<'_>) -> Vec<Opt> {
        self.spec().args.iter().map(|a| Opt { value: a.clone(), note: String::new() }).collect()
    }
    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()>;
    /// A key pressed in a menu this command opened.
    fn menu<'a>(&'a self, _act: &'a MenuAct, _cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// A spec with no handler of its own, for commands the engine intercepts.
struct Listed(CommandSpec);

impl Command for Listed {
    fn spec(&self) -> &CommandSpec {
        &self.0
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let message = format!("/{} is handled by the engine and cannot run here", self.0.name);
            let _ = cx.events().send(Event::Error { message }).await;
        })
    }
}

#[derive(Default)]
struct Table {
    by_name: BTreeMap<String, Arc<dyn Command>>,
    /// Alias to command name.
    aliases: HashMap<String, String>,
}

impl Table {
    fn has(&self, name: &str) -> bool {
        self.by_name.contains_key(name) || self.aliases.contains_key(name)
    }

    fn get(&self, name: &str) -> Option<Arc<dyn Command>> {
        let name = self.aliases.get(name).map_or(name, String::as_str);
        self.by_name.get(name).cloned()
    }

    /// A primary shows when the command it runs is registered.
    fn shows(&self, p: &Primary) -> bool {
        self.has(p.runs())
    }

    /// A child shows when its target is registered (a joined target: when one of its
    /// `target-...` commands is).
    fn lists(&self, c: &Child) -> bool {
        match c.route {
            Route::To { target, join: true, .. } => {
                let prefix = format!("{target}-");
                self.by_name.keys().any(|k| k.starts_with(&prefix))
            }
            Route::To { target, .. } => self.has(target),
            Route::Bare | Route::Open | Route::Pass => true,
        }
    }

    /// Typed names that stand for a visible command, each with the name the list shows: the
    /// listed primaries (their aliases show as the primary) and the skill and agent commands.
    fn visible(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for p in primaries::table().iter().filter(|p| p.listed && self.shows(p)) {
            for typed in std::iter::once(p.name).chain(p.aliases.iter().copied()) {
                out.push((typed.to_string(), p.name.to_string()));
            }
        }
        for (name, c) in &self.by_name {
            if matches!(c.spec().kind, CommandKind::Skill | CommandKind::Agent) {
                out.push((name.clone(), name.clone()));
                out.extend(c.spec().aliases.iter().map(|a| (a.clone(), name.clone())));
            }
        }
        out
    }
}

/// The settings screens by name, with what each holds (`/settings essentials`).
const SETTINGS_GROUPS: [(&str, &str); 7] = [
    ("essentials", "The settings most people change"),
    ("models", "Which model each role uses, and how hard it thinks"),
    ("work", "How agents work and what they may do"),
    ("git", "Branches, commits and the rules around them"),
    ("context", "What goes into the context and when it shrinks"),
    ("screen", "How teff looks and prints"),
    ("changed", "Settings that differ from the default"),
];

/// The models with a key, each with its provider.
fn model_options(cx: &CommandCx<'_>) -> Vec<Opt> {
    cx.models()
        .choices()
        .into_iter()
        .filter(|c| c.has_key)
        .map(|c| Opt { value: c.key.to_string(), note: c.key.provider.clone() })
        .collect()
}

/// How long ago, in whole minutes, hours or days.
fn age(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        1..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        _ => format!("{} d ago", minutes / 1440),
    }
}

/// The earlier sessions, each with its age and title.
fn resume_options(sessions: &[SessionSummary]) -> Vec<Opt> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    sessions
        .iter()
        .map(|s| {
            let note = if s.title.is_empty() { age(now - s.started) } else { format!("{} · {}", age(now - s.started), s.title) };
            Opt { value: s.id.clone(), note }
        })
        .collect()
}

fn settings_options() -> Vec<Opt> {
    SETTINGS_GROUPS.iter().map(|(name, what)| Opt { value: (*name).into(), note: (*what).into() }).collect()
}

/// The providers whose models have a key (`connected`) or have none.
fn provider_options(cx: &CommandCx<'_>, connected: bool) -> Vec<Opt> {
    let mut seen: BTreeMap<String, bool> = BTreeMap::new();
    for choice in cx.models().choices() {
        *seen.entry(choice.key.provider).or_default() |= choice.has_key;
    }
    seen.into_iter().filter(|(_, has_key)| *has_key == connected).map(|(name, _)| Opt { value: name, note: String::new() }).collect()
}

/// What the row of a child offers after a space: `/providers add` the providers without a key.
fn child_options(p: &Primary, c: &Child, cx: &CommandCx<'_>) -> Vec<Opt> {
    match (p.name, c.name) {
        ("providers", "add") => provider_options(cx, false),
        ("providers", "remove") => provider_options(cx, true),
        _ => Vec::new(),
    }
}

/// The options as the values and their notes; no notes at all when none has text.
fn split_options(options: Vec<Opt>) -> (Vec<String>, Vec<String>) {
    let noted = options.iter().any(|o| !o.note.is_empty());
    let notes = if noted { options.iter().map(|o| o.note.clone()).collect() } else { Vec::new() };
    (options.into_iter().map(|o| o.value).collect(), notes)
}

#[derive(Default)]
pub struct Registry {
    table: RwLock<Table>,
    /// Open menus: menu id to the name of the command that owns it.
    open: Mutex<HashMap<String, String>>,
    /// The last command list sent, so a changed one is sent again.
    sent: Mutex<Option<Vec<CommandInfo>>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A duplicate name or alias is a wiring bug and panics.
    pub fn register(&self, c: Arc<dyn Command>) {
        let spec = c.spec().clone();
        assert!(
            spec.summary.chars().count() <= 60,
            "the summary of /{} is longer than 60 characters",
            spec.name
        );
        let mut table = self.table.write().unwrap_or_else(|p| p.into_inner());
        for taken in std::iter::once(&spec.name).chain(&spec.aliases) {
            assert!(
                !table.by_name.contains_key(taken) && !table.aliases.contains_key(taken),
                "two commands are named /{taken}"
            );
        }
        for alias in &spec.aliases {
            table.aliases.insert(alias.clone(), spec.name.clone());
        }
        table.by_name.insert(spec.name, c);
    }

    /// Lists a command the engine routes itself: it shows in `/help` and `/` completion, and
    /// its own handler never runs.
    pub fn register_spec(&self, spec: CommandSpec) {
        self.register(Arc::new(Listed(spec)));
    }

    /// Sorted by name.
    pub fn specs(&self) -> Vec<CommandSpec> {
        self.read().by_name.values().map(|c| c.spec().clone()).collect()
    }

    /// By name or alias.
    pub fn find(&self, name: &str) -> Option<Arc<dyn Command>> {
        let table = self.read();
        let name = table.aliases.get(name).map_or(name, String::as_str);
        table.by_name.get(name).cloned()
    }

    /// The command `name` names: itself or an alias, else the one visible name that starts
    /// with it (`/mod` is `/model`), else the one command of any name that does. `Err` holds
    /// the candidates when the prefix fits several (empty: none).
    pub fn resolve(&self, name: &str) -> Result<Arc<dyn Command>, Vec<String>> {
        if let Some(found) = self.find(name) {
            return Ok(found);
        }
        let table = self.read();
        if name.is_empty() {
            return Err(Vec::new());
        }
        // A primary typed in full that no command is named after (`/settings`, `/login`).
        if let Some(command) = primaries::find(name).and_then(|p| table.get(p.runs())) {
            return Ok(command);
        }
        let mut shown: Vec<String> =
            table.visible().into_iter().filter(|(typed, _)| typed.starts_with(name)).map(|(_, shown)| shown).collect();
        shown.sort();
        shown.dedup();
        if shown.len() > 1 {
            return Err(shown);
        }
        if let Some(one) = shown.first() {
            let runs = primaries::find(one).map_or_else(|| one.clone(), |p| p.runs().to_string());
            let command = table.get(&runs);
            return command.ok_or_else(Vec::new);
        }
        let mut fits: Vec<String> = table
            .by_name
            .keys()
            .filter(|k| !name.is_empty() && k.starts_with(name))
            .cloned()
            .collect();
        // An alias that fits stands for its command.
        for (alias, target) in &table.aliases {
            if !name.is_empty() && alias.starts_with(name) && !fits.contains(target) {
                fits.push(target.clone());
            }
        }
        fits.sort();
        match fits.as_slice() {
            [one] => table.by_name.get(one).cloned().ok_or_else(Vec::new),
            _ => Err(fits),
        }
    }

    /// The `dash_args` command whose name plus `-` starts `name` (the longest one), with the
    /// rest of `name` after that dash.
    fn dash(&self, name: &str) -> Option<(Arc<dyn Command>, String)> {
        let table = self.read();
        table
            .by_name
            .values()
            .filter(|c| c.spec().dash_args)
            .filter_map(|c| {
                let rest = name.strip_prefix(c.spec().name.as_str())?.strip_prefix('-')?;
                (!rest.is_empty()).then(|| (c.clone(), rest.to_string()))
            })
            .max_by_key(|(c, _)| c.spec().name.len())
    }

    /// Up to three registered names, visible or hidden, close to `name`.
    pub fn nearest(&self, name: &str) -> Vec<String> {
        let table = self.read();
        let primaries = table.visible().into_iter().map(|(typed, _)| typed);
        let mut names: Vec<String> =
            table.by_name.keys().chain(table.aliases.keys()).cloned().chain(primaries).collect();
        names.sort();
        names.dedup();
        let mut ranked: Vec<(usize, String)> = names
            .into_iter()
            .map(|k| (distance(name, &k), k))
            .filter(|(d, k)| *d <= 1 || k.starts_with(name) || name.starts_with(k.as_str()))
            .collect();
        ranked.sort();
        ranked.into_iter().take(3).map(|(_, k)| k).collect()
    }

    /// The visible primaries with the children that show, in table order.
    pub(crate) fn primaries(&self) -> Vec<(&'static Primary, Vec<&'static Child>)> {
        let table = self.read();
        primaries::table()
            .iter()
            .filter(|p| table.shows(p))
            .map(|p| (p, p.children.iter().filter(|c| table.lists(c)).collect()))
            .collect()
    }

    // [SOT:cmd:hidden] a primary, a child, a hidden command or a skill per row; every non-primary command stays runnable.
    fn rows(&self, cx: &CommandCx<'_>, sessions: &[SessionSummary]) -> Vec<CommandInfo> {
        let table = self.read();
        let shown: Vec<&'static Primary> = primaries::table().iter().filter(|p| table.shows(p)).collect();
        let listed: Vec<&'static Primary> = shown.iter().copied().filter(|p| p.listed).collect();
        let mut rows: Vec<CommandInfo> = listed
            .iter()
            .map(|p| {
                let options = match p.name {
                    "model" => model_options(cx),
                    "resume" => resume_options(sessions),
                    "settings" => settings_options(),
                    _ => primary_words(p).into_iter().map(|value| Opt { value, note: String::new() }).collect(),
                };
                let (args, arg_notes) = split_options(options);
                CommandInfo {
                    args,
                    arg_notes,
                    kind: CommandKind::Command,
                    keywords: p.keywords.iter().map(|k| (*k).to_string()).collect(),
                    ..CommandInfo::new(p.name, p.summary)
                }
            })
            .collect();
        for p in &listed {
            rows.extend(p.children.iter().filter(|c| c.listed && table.lists(c)).map(|c| {
                let (args, arg_notes) = split_options(child_options(p, c, cx));
                CommandInfo {
                    args,
                    arg_notes,
                    kind: CommandKind::Child,
                    parent: Some(p.name.to_string()),
                    keywords: c.keywords.iter().map(|k| (*k).to_string()).collect(),
                    ..CommandInfo::new(c.name, c.summary)
                }
            }));
        }
        let (skills, rest): (Vec<_>, Vec<_>) =
            table.by_name.values().map(|c| c.spec()).partition(|s| s.kind == CommandKind::Skill);
        let (agents, others): (Vec<_>, Vec<_>) =
            rest.into_iter().partition(|s| s.kind == CommandKind::Agent);
        rows.extend(others.into_iter().filter(|s| !listed.iter().any(|p| p.name == s.name)).map(|s| CommandInfo {
            args: s.args.clone(),
            hidden: true,
            canonical: primaries::place_of(&s.name).map(|(p, c)| primaries::typed(p, c)),
            ..CommandInfo::new(&s.name, &s.summary)
        }));
        rows.extend(agents.into_iter().map(|s| CommandInfo {
            args: s.args.clone(),
            kind: CommandKind::Agent,
            ..CommandInfo::new(&s.name, &s.summary)
        }));
        rows.extend(skills.into_iter().map(|s| CommandInfo {
            args: s.args.clone(),
            kind: CommandKind::Skill,
            ..CommandInfo::new(&s.name, &s.summary)
        }));
        rows.extend(super::settings_index::command_rows());
        rows
    }

    /// The rows now, with the earlier sessions read off the runtime.
    async fn fresh(&self, cx: &mut CommandCx<'_>) -> Vec<CommandInfo> {
        let (db, current) = (cx.db().clone(), cx.session().0.clone());
        let sessions = tokio::task::spawn_blocking(move || recent_sessions(&db, 20, Some(&current)))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        self.rows(cx, &sessions)
    }

    /// Sends the list again when its rows differ from the list sent last.
    async fn refresh(&self, cx: &mut CommandCx<'_>) {
        let fresh = self.fresh(cx).await;
        let changed = {
            let mut sent = self.sent.lock().unwrap_or_else(|p| p.into_inner());
            let changed = sent.as_ref().is_some_and(|before| *before != fresh);
            if changed {
                *sent = Some(fresh.clone());
            }
            changed
        };
        if changed {
            let _ = cx.events().send(Event::CommandList { commands: fresh }).await;
        }
    }

    /// What `/help` says a child does: its target's own summary when that is registered.
    pub(crate) fn child_summary(&self, c: &Child) -> String {
        let target = match c.route {
            Route::To { target, join: false, .. } => self.find(target),
            _ => None,
        };
        target.map_or_else(|| c.summary.to_string(), |t| t.spec().summary.clone())
    }

    /// The name and arguments `/name args` runs as: a primary maps to the command that
    /// implements it and its first word to the child, and `primary-child` or `primary:child`
    /// is `primary child`. A registered name always wins.
    fn routed(&self, name: &str, args: &str) -> (String, String) {
        if let Some(p) = primaries::find(name) {
            return Self::enter(p, args);
        }
        if let (None, Some((p, c))) = (self.find(name), primaries::split(name)) {
            let rest = args.trim_start();
            let words = if rest.is_empty() { c.name.to_string() } else { format!("{} {rest}", c.name) };
            return Self::enter(p, &words);
        }
        (name.into(), args.into())
    }

    /// `/primary args`: the command it runs and what its first word makes of the arguments.
    fn enter(p: &Primary, args: &str) -> (String, String) {
        let runs = p.runs().to_string();
        let rest = args.trim_start();
        let (word, tail) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(w, t)| (w, t.trim_start()));
        let Some(c) = p.child(word) else {
            return (runs, args.into());
        };
        match c.route {
            Route::Bare => (runs, tail.into()),
            Route::Open if tail.is_empty() => (runs, String::new()),
            Route::Open => (runs, rest.into()),
            Route::Pass => (runs, rest.into()),
            Route::To { target, args: fixed, join } => {
                let (target, tail) = match (join, tail.split_once(char::is_whitespace)) {
                    (false, _) => (target.to_string(), tail),
                    (true, Some((next, more))) => (format!("{target}-{next}"), more.trim_start()),
                    (true, None) if tail.is_empty() => (target.to_string(), tail),
                    (true, None) => (format!("{target}-{tail}"), ""),
                };
                let args: Vec<&str> = [fixed, tail].into_iter().filter(|a| !a.is_empty()).collect();
                (target, args.join(" "))
            }
        }
    }

    pub(crate) fn set_owner(&self, menu: &str, owner: &str) {
        self.owners().insert(menu.into(), owner.into());
    }

    pub(crate) fn forget_owner(&self, menu: &str) {
        self.owners().remove(menu);
    }

    fn owner(&self, menu: &str) -> Option<String> {
        self.owners().get(menu).cloned()
    }

    fn owners(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.open.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Table> {
        self.table.read().unwrap_or_else(|p| p.into_inner())
    }
}

impl Commands for Registry {
    fn canonical(&self, name: &str) -> Option<String> {
        let (name, _) = self.routed(name, "");
        let command = self.resolve(&name).ok().or_else(|| self.dash(&name).map(|(c, _)| c))?;
        Some(command.spec().name.clone())
    }

    // [SOT:cmd:route] one function maps a typed name, child and separator to the command that runs.
    fn route(&self, name: &str, args: &str) -> (String, String) {
        let (target, args) = self.routed(name, args);
        let refused = primaries::find(name).is_some_and(|p| p.runs() == target)
            && !args.trim().is_empty()
            && self.find(&target).is_some_and(|c| !c.spec().takes_args);
        if refused {
            return (format!("{REFUSED}{target}"), args);
        }
        (target, args)
    }

    fn run<'a>(&'a self, name: &'a str, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // The pair is already routed (`Runtime::route_op`, `route`): routing it again would
            // read the word after a Bare child as a second child.
            let (name, mut args) = (name, args.to_string());
            if let Some(target) = name.strip_prefix(REFUSED)
                && let Ok(command) = self.resolve(target)
                && let Some(message) = refusal(target, &command, &args)
            {
                let _ = cx.events().send(Event::Error { message }).await;
            }
            if name.starts_with(REFUSED) {
                return;
            }
            let command = match self.resolve(name) {
                Ok(command) => command,
                Err(fits) if !fits.is_empty() => {
                    let listed: Vec<String> = fits.iter().map(|n| format!("/{n}")).collect();
                    let _ = cx
                        .events()
                        .send(Event::Error {
                            message: format!("/{name} fits several commands: {}", listed.join(", ")),
                        })
                        .await;
                    return;
                }
                Err(_) if self.dash(name).is_some() => {
                    let (command, rest) = self.dash(name).expect("checked above");
                    args = format!("{rest} {}", args.trim()).trim_end().to_string();
                    command
                }
                Err(_) => {
                    let near = self.nearest(name);
                    let hint = if near.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; did you mean {}?",
                            near.iter().map(|n| format!("/{n}")).collect::<Vec<_>>().join(", ")
                        )
                    };
                    let _ = cx
                        .events()
                        .send(Event::Error {
                            message: format!("unknown command /{name}{hint}"),
                        })
                        .await;
                    return;
                }
            };
            if command.spec().orchestrator_only && cx.agent().role() != Role::Orchestrator {
                let _ = cx
                    .events()
                    .send(Event::Error {
                        message: format!("/{name} runs only in the orchestrator's session"),
                    })
                    .await;
                return;
            }
            if let Some(message) = refusal(name, &command, &args) {
                let _ = cx.events().send(Event::Error { message }).await;
                return;
            }
            // A captured `/permissions` needs the mode in use; its printed list has the configured one.
            if cx.screens() && name == "permissions" && screens::wants(name, &args) {
                let _ = cx.events().send(screens::live_mode(cx.mode())).await;
            }
            command.run(&args, cx).await;
            self.refresh(cx).await;
        })
    }

    fn started<'a>(&'a self, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let commands = self.fresh(cx).await;
            *self.sent.lock().unwrap_or_else(|p| p.into_inner()) = Some(commands.clone());
            let _ = cx.events().send(Event::CommandList { commands }).await;
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let command = self.owner(&act.menu).and_then(|owner| self.find(&owner));
            if act.key == "esc" {
                self.forget_owner(&act.menu);
            }
            match command {
                Some(command) => {
                    command.menu(act, cx).await;
                    self.refresh(cx).await;
                }
                None if act.key != "esc" => {
                    // A menu nobody owns any more: close it on the front end.
                    let _ = cx
                        .events()
                        .send(Event::MenuClosed {
                            menu: act.menu.clone(),
                        })
                        .await;
                }
                None => {}
            }
        })
    }
}

/// Edit distance over characters where swapping two neighbours counts once (`hlep`, `help`).
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}
