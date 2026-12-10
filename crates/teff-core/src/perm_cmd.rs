//! `/permissions`: list, remove, copy to the global file and accept learned approvals.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use crate::commands::{Command, CommandSpec, Registry, say, say_lines, section};
use crate::config::{self, TeffHome};
use crate::engine::{CommandCx, EngineBuilder};
use crate::learned::{Entry, LearnError, LearnedStore, Scope};
use crate::session::Prepared;

const LIST_CAP: usize = 40;
const SIG_CUT: usize = 90;
const UNPINNED: &str = "the project file changed outside teff; review it, then /permissions accept";
const DROPPED: &str = "dropped on accept: ";

enum Id {
    Learned(String),
    Legacy(usize),
}

// [SOT:perm:command] The /permissions slash command; edits approvals only through LearnedStore.
pub struct PermissionsCommand {
    spec: CommandSpec,
    store: Arc<LearnedStore>,
    home: TeffHome,
    launch: PathBuf,
}

impl PermissionsCommand {
    pub fn new(store: Arc<LearnedStore>, home: TeffHome, launch: PathBuf) -> Self {
        let spec = CommandSpec::new(
            "permissions",
            "List and edit learned approvals",
            "/permissions [list [all]|remove <id>|global <id>|accept]",
        )
        .with_args(&["list", "remove", "global", "accept"]);
        PermissionsCommand { spec, store, home, launch }
    }
}

/// Registers `/permissions` when a `Registry` and a `LearnedStore` are both in the slots.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let (Some(registry), Some(store)) = (b.get::<Registry>(), b.get::<LearnedStore>()) else {
        return;
    };
    registry.register(Arc::new(PermissionsCommand::new(store, p.home.clone(), p.launch.clone())));
}

fn is_learned_id(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_id(s: &str) -> Option<Id> {
    if is_learned_id(s) {
        return Some(Id::Learned(s.to_string()));
    }
    let n = s.strip_prefix("legacy:")?;
    if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    n.parse::<usize>().ok().filter(|n| *n >= 1).map(Id::Legacy)
}

fn cut_sig(sig: &str) -> String {
    let flat: String = sig.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if flat.chars().count() <= SIG_CUT {
        return flat;
    }
    let head: String = flat.chars().take(SIG_CUT).collect();
    format!("{head}…")
}

fn entry_line(e: &Entry) -> String {
    let scope = match e.scope {
        Scope::Project => "project",
        Scope::Global => "global",
    };
    format!("{}  {scope}  {}  x{}  {}  {}", e.id, e.state.as_str(), e.count, e.last, cut_sig(&e.sig))
}

/// The patterns `permissions.<key>` holds in one config file; empty when the file or key is missing.
fn file_patterns(path: &Path, key: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(table) = text.parse::<toml::Table>() else { return Vec::new() };
    table
        .get("permissions")
        .and_then(|p| p.get(key))
        .and_then(toml::Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// The layers a leaf's source names: (project file set it, a global file set it).
fn layers_of(source: &str, project_dir: &Path) -> (bool, bool) {
    let mut found = (false, false);
    for part in source.split(" + ").filter(|p| *p != "default") {
        if Path::new(part).starts_with(project_dir) {
            found.0 = true;
        } else {
            found.1 = true;
        }
    }
    found
}

/// Project entries first, then global; newest `last` first within a scope.
fn ordered(mut entries: Vec<Entry>) -> Vec<Entry> {
    let rank = |s: Scope| usize::from(s == Scope::Global);
    entries.sort_by(|a, b| rank(a.scope).cmp(&rank(b.scope)).then_with(|| b.last.cmp(&a.last)));
    entries
}

fn failure(e: &LearnError) -> String {
    match e {
        LearnError::Unpinned => UNPINNED.to_string(),
        other => other.to_string(),
    }
}

impl PermissionsCommand {
    fn usage(&self, cx: &CommandCx<'_>) {
        say(cx, &format!("usage: {}", self.spec.usage));
    }

    /// The `rules` section: the effective mode and each deny, ask and allow pattern with its layer.
    fn rules_lines(&self, cx: &CommandCx<'_>) -> Vec<String> {
        let mut lines = Vec::new();
        match config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch) {
            Err(e) => lines.push(format!("cannot read the settings: {e}")),
            Ok((settings, sources)) => {
                let project_dir = cx.project().root.join(".teff");
                let all = config::leaves(&settings, &sources);
                let leaf = |key: &str| all.iter().find(|l| l.key == key);
                if let Some(mode) = leaf("permissions.mode") {
                    let (project, global) = layers_of(&mode.source, &project_dir);
                    let layer = if project { "project" } else if global { "user" } else { "default" };
                    let value = mode.value.as_str().map_or_else(|| mode.value.to_string(), String::from);
                    lines.push(format!("mode   {value}  ({layer})"));
                }
                for key in ["deny", "ask", "allow"] {
                    let Some(leaf) = leaf(&format!("permissions.{key}")) else { continue };
                    let (project, global) = layers_of(&leaf.source, &project_dir);
                    let in_project = if project { file_patterns(&project_dir.join("config.toml"), key) } else { Vec::new() };
                    let in_user = if global { file_patterns(&self.home.config_toml(), key) } else { Vec::new() };
                    let patterns: Vec<&str> =
                        leaf.value.as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
                    if patterns.is_empty() {
                        lines.push(format!("{key:<6} (none)"));
                    }
                    for pattern in patterns {
                        let layer = if in_project.iter().any(|p| p == pattern) {
                            "project"
                        } else if in_user.iter().any(|p| p == pattern) {
                            "user"
                        } else {
                            "default"
                        };
                        lines.push(format!("{key:<6} {pattern}  ({layer})"));
                    }
                }
            }
        }
        lines.push("change with: teff config permissions.<key> <value>".to_string());
        lines
    }

    async fn list(&self, all: bool, cx: &mut CommandCx<'_>) {
        section(cx, "rules");
        let rules = self.rules_lines(cx);
        say_lines(cx, &rules).await;
        let entries = ordered(self.store.entries());
        section(cx, "learned approvals");
        if entries.is_empty() {
            say(cx, "no learned approvals");
        } else {
            let shown = if all { entries.len() } else { entries.len().min(LIST_CAP) };
            let mut lines: Vec<String> = entries.iter().take(shown).map(entry_line).collect();
            if shown < entries.len() {
                lines.push(format!("and {} more (use /permissions list all)", entries.len() - shown));
            }
            say_lines(cx, &lines).await;
        }
        let legacy = cx.library().rules(&cx.project().id).unwrap_or_default();
        if !legacy.is_empty() {
            section(cx, "old rules");
            let lines: Vec<String> =
                legacy.iter().enumerate().map(|(i, r)| format!("legacy:{}  {r}", i + 1)).collect();
            say_lines(cx, &lines).await;
        }
        let warnings = self.store.warnings();
        if !warnings.is_empty() {
            say_lines(cx, &warnings).await;
        }
    }

    fn remove(&self, arg: &str, cx: &CommandCx<'_>) {
        match parse_id(arg) {
            Some(Id::Learned(id)) => match self.store.remove(&id) {
                Ok(true) => say(cx, &format!("removed {id}")),
                Ok(false) => say(cx, &format!("no entry {id}")),
                Err(e) => say(cx, &failure(&e)),
            },
            Some(Id::Legacy(n)) => self.remove_legacy(n, arg, cx),
            None => self.usage(cx),
        }
    }

    fn remove_legacy(&self, n: usize, arg: &str, cx: &CommandCx<'_>) {
        let project = &cx.project().id;
        let rules = match cx.library().rules(project) {
            Ok(r) => r,
            Err(e) => return say(cx, &format!("could not read the old rules: {e}")),
        };
        let Some(rule) = rules.get(n - 1) else {
            return say(cx, &format!("no entry {arg}"));
        };
        match cx.library().remove_rule(project, rule) {
            Ok(true) => say(cx, &format!("removed {arg}")),
            Ok(false) => say(cx, &format!("no entry {arg}")),
            Err(e) => say(cx, &format!("could not remove {arg}: {e}")),
        }
    }

    fn global(&self, arg: &str, cx: &CommandCx<'_>) {
        if !is_learned_id(arg) {
            return self.usage(cx);
        }
        match self.store.copy_to_global(arg) {
            Ok(true) => say(cx, &format!("copied {arg} to the global file")),
            Ok(false) => say(cx, &format!("no project entry {arg}")),
            Err(e) => say(cx, &failure(&e)),
        }
    }

    async fn accept(&self, cx: &mut CommandCx<'_>) {
        match self.store.accept_changed() {
            Ok(n) => {
                let mut lines = vec![format!("honouring {n} entries in .teff/permissions.toml")];
                lines.extend(self.store.warnings().into_iter().filter(|w| w.starts_with(DROPPED)));
                lines.push("accept only after reading .teff/permissions.toml: its entries allow commands".to_string());
                say_lines(cx, &lines).await;
            }
            Err(e) => say(cx, &failure(&e)),
        }
    }
}

impl Command for PermissionsCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let words: Vec<&str> = args.split_whitespace().collect();
            match words.as_slice() {
                [] | ["list"] => self.list(false, cx).await,
                ["list", "all"] => self.list(true, cx).await,
                ["remove", id] => self.remove(id, cx),
                ["global", id] => self.global(id, cx),
                ["accept"] => self.accept(cx).await,
                _ => self.usage(cx),
            }
        })
    }
}
