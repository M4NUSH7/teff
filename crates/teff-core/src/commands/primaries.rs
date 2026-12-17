//! The 17 listed commands and `session`, unlisted: the one table that gives a typed name its meaning.
//! No command file renames itself; `Registry::route` reads this table.

use std::sync::Once;

use crate::protocol::MenuTab;

/// What a child does with the word that names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Run the primary with no argument; what follows the word is the target's own.
    Bare,
    /// `Bare` when nothing follows the word; otherwise the word stays, because the target reads
    /// it as its own subcommand (`/memory show 42`).
    Open,
    /// The primary's own command takes the word as its first argument.
    Pass,
    /// Run command `target` with the fixed `args` first; `join` glues the next word to the
    /// target with `-` (`/workflow neverprune true` runs `/neverprune-true`).
    To { target: &'static str, args: &'static str, join: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct Child {
    pub name: &'static str,
    /// At most 60 characters.
    pub summary: &'static str,
    pub keywords: &'static [&'static str],
    pub route: Route,
    /// False hides the row from the `/` list; the name still runs.
    pub listed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Primary {
    pub name: &'static str,
    /// The command that implements it, when that is not the primary's own name.
    pub runs: Option<&'static str>,
    pub aliases: &'static [&'static str],
    /// At most 60 characters.
    pub summary: &'static str,
    pub keywords: &'static [&'static str],
    pub children: &'static [Child],
    /// Hidden old names and the child each now belongs to; an empty child is the primary itself.
    pub old: &'static [(&'static str, &'static str)],
    /// False hides the row from the `/` list; the name still runs.
    pub listed: bool,
}

impl Primary {
    /// The registered command this primary runs as.
    pub fn runs(&self) -> &'static str {
        self.runs.unwrap_or(self.name)
    }

    /// True for the primary's name or one of its aliases.
    pub fn is_named(&self, name: &str) -> bool {
        self.name == name || self.aliases.contains(&name)
    }

    pub fn child(&self, name: &str) -> Option<&'static Child> {
        self.children.iter().find(|c| !name.is_empty() && c.name == name)
    }
}

const fn child(
    name: &'static str,
    summary: &'static str,
    keywords: &'static [&'static str],
    route: Route,
) -> Child {
    Child { name, summary, keywords, route, listed: true }
}

/// A child that runs by its name but is not a row of the `/` list.
const fn hidden(
    name: &'static str,
    summary: &'static str,
    keywords: &'static [&'static str],
    route: Route,
) -> Child {
    Child { name, summary, keywords, route, listed: false }
}

const fn to(target: &'static str) -> Route {
    Route::To { target, args: "", join: false }
}

const MODEL: [Child; 7] = [
    hidden("main", "The model every role uses unless it sets its own", &["default", "all", "every", "base"], Route::Pass),
    hidden("orchestrator", "The model that plans and talks to you", &["plan", "lead", "chat", "main"], Route::Pass),
    hidden("implementor", "The model that writes the code", &["code", "write", "build", "edit"], Route::Pass),
    hidden("worker", "The model for small delegated tasks", &["task", "delegate", "subagent", "cheap"], Route::Pass),
    hidden("reviewer", "The model that reviews and judges the work", &["review", "judge", "critic", "grader"], Route::Pass),
    hidden("utility", "The model for titles, summaries and memory", &["title", "summary", "memory", "compile"], Route::Pass),
    hidden("decision", "How decisions are judged: source and mode", &["judge", "decision", "source", "cascade"], Route::Pass),
];

const SETTINGS: [Child; 6] = [
    hidden("models", "Models and their effort", &["model", "effort", "provider", "role"], Route::Pass),
    hidden("harness", "What teff adds around the model, one toggle each", &["rtk", "harness", "compression", "toggle"], Route::Pass),
    hidden("output", "Output style and how much teff prints", &["style", "verbose", "efficient", "descriptive"], Route::Pass),
    hidden("workflow", "Roles, routing, gate and checks", &["roles", "routing", "gate", "checks", "project"], Route::Pass),
    hidden("cache", "Prompt caching per agent type", &["cache", "prompt", "ttl", "tokens"], Route::Pass),
    hidden("hooks", "Hooks and their last result", &["hook", "script", "event", "template"], Route::Pass),
];

const SESSION: [Child; 5] = [
    hidden("new", "Start a fresh session", &["new", "clear", "fresh", "restart"], to("new")),
    hidden("resume", "Reopen an earlier session", &["resume", "history", "open", "previous"], to("resume")),
    hidden("compact", "Compact the context now", &["compact", "shrink", "summarize", "context"], to("compact")),
    hidden("handoff", "Write a handoff document", &["handoff", "notes", "document", "next"], to("handoff")),
    hidden("quit", "End the session", &["quit", "exit", "end", "close"], to("quit")),
];

const CONTEXT: [Child; 3] = [
    hidden("usage", "What fills the context window", &["usage", "window", "tokens", "fill"], Route::Bare),
    hidden("budget", "Show spend, output caps and cache health", &["budget", "spend", "limit", "cost"], to("budget")),
    hidden("stats", "Spend, cache, calls and speed by scope and window", &["stats", "spend", "cache", "speed", "calls"], to("stats")),
];

const AGENTS: [Child; 6] = [
    hidden("list", "Running and queued agents", &["list", "running", "queued", "status"], Route::Bare),
    hidden("orchestrator", "List or switch orchestrator sessions", &["orchestrator", "switch", "session", "list"], to("orchestrator")),
    hidden("stop", "Remove an orchestrator session", &["stop", "kill", "remove", "orchestrator"], to("orchestrator-kill")),
    child("reply", "Answer an agent's open message", &["reply", "answer", "message", "mailbox"], to("reply")),
    child("batch", "Run a file of independent tasks as one batch", &["batch", "tasks", "queue", "file"], to("batch")),
    child("direct", "Run a prompt without the planning question", &["direct", "prompt", "skip", "bypass"], to("direct")),
];

const WORKFLOW: [Child; 6] = [
    child("waves", "The wave plan and each wave's state", &["waves", "plan", "state", "progress"], to("waves")),
    child("gate", "Gate bands, decisions, calibration, routing", &["gate", "verdict", "evidence", "check"], to("gate")),
    child("git", "Show branch, changes and git policy", &["git", "branch", "policy", "changes"], to("git")),
    child("branches", "List local branches with owner and neverprune", &["branches", "owner", "prune", "ahead"], to("branches")),
    hidden(
        "neverprune",
        "Keep a branch from pruning: true or false",
        &["neverprune", "protect", "branch", "prune"],
        Route::To { target: "neverprune", args: "", join: true },
    ),
    hidden("roles", "Roles, routing, gate and checks of this project", &["roles", "routing", "gate", "checks"], to("workflow")),
];

const MEMORY: [Child; 4] = [
    hidden("show", "Browse the project's compiled memories", &["memory", "browse", "list", "search"], Route::Open),
    child("compile", "Compile decisions and failed turns into memories", &["compile", "decisions", "turns", "learn"], to("compile-memory")),
    hidden("sot", "Edit the project's source-of-truth keywords", &["sot", "source", "truth", "vocabulary"], to("sot")),
    child("keywords", "Edit the project's source-of-truth keywords", &["keywords", "sot", "source", "truth", "vocabulary"], to("sot")),
];

const SKILLS: [Child; 3] = [
    hidden("browse", "List every skill", &["skills", "list", "browse", "all"], Route::Pass),
    hidden("hide", "Hide a skill from the next session", &["hide", "disable", "off", "skill"], Route::Pass),
    hidden("show", "Show a hidden skill again", &["show", "enable", "on", "skill"], Route::Pass),
];

const MCP: [Child; 3] = [
    child("add", "Add an MCP server", &["add", "server", "new", "connect"], Route::Pass),
    hidden("remove", "Remove an MCP server", &["remove", "delete", "server", "disconnect"], Route::Pass),
    hidden("list", "List servers and toggle their tools", &["list", "servers", "tools", "toggle"], Route::Bare),
];

const PROVIDERS: [Child; 5] = [
    child("add", "Add a provider and its API key", &["add", "key", "login", "new"], Route::Pass),
    child("check", "Check that a provider answers", &["check", "test", "ping", "key"], Route::Pass),
    child("remove", "Remove a provider and its key", &["remove", "delete", "logout", "key"], Route::Pass),
    hidden("decisions", "Choose the typed-decision source and its key", &["decisions", "judge", "source"], to("providers-decisions")),
    hidden("wipe-credentials", "Delete every stored key and custom provider", &["wipe", "erase", "credentials", "keys", "secret"], to("wipe-credentials")),
];

const PERMISSIONS: [Child; 5] = [
    hidden("mode", "Show or set the permission mode", &["mode", "manual", "auto", "yolo"], to("mode")),
    hidden("rules", "List and edit learned approvals", &["rules", "approvals", "learned", "allow", "deny"], Route::Bare),
    hidden(
        "manual",
        "Ask before anything that changes something",
        &["manual", "ask", "careful"],
        Route::To { target: "mode", args: "manual", join: false },
    ),
    hidden(
        "auto",
        "Run routine edits inside the project without asking",
        &["auto", "routine", "edits"],
        Route::To { target: "mode", args: "auto", join: false },
    ),
    hidden(
        "yolo",
        "Ask nothing inside the project",
        &["yolo", "unattended", "trust"],
        Route::To { target: "mode", args: "yolo", join: false },
    ),
];

const HELP: [Child; 4] = [
    child("keys", "The keys and what they do", &["keys", "shortcuts", "keyboard", "bindings"], Route::Pass),
    child("commands", "The commands and what they do", &["commands", "list", "names", "usage"], Route::Pass),
    hidden("doctor", "Check the installation and project", &["doctor", "health", "check", "install"], to("doctor")),
    child("health", "Check the installation and project", &["health", "doctor", "check", "install"], to("doctor")),
];

// [SOT:cmd:primaries] the 17 listed commands in list order and `session` unlisted, each with its children, keywords and old names.
static TABLE: [Primary; 18] = [
    Primary {
        name: "new",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Start a fresh session",
        keywords: &["clear", "fresh", "restart", "reset"],
        children: &[],
        old: &[("clear", "")],
    },
    Primary {
        name: "resume",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Open an earlier session",
        keywords: &["history", "previous", "earlier", "continue"],
        children: &[],
        old: &[],
    },
    Primary {
        name: "rename",
        listed: true,
        runs: None,
        aliases: &["name", "title"],
        summary: "Give this session a name",
        keywords: &["name", "title", "label", "call"],
        children: &[],
        old: &[],
    },
    Primary {
        name: "model",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Choose the models",
        keywords: &["llm", "provider", "orchestrator", "worker", "reviewer", "judge", "decision", "effort"],
        children: &MODEL,
        old: &[
            ("agent-config", ""),
            ("agent-config-orchestrator", "orchestrator"),
            ("agent-config-implementor", "implementor"),
            ("agent-config-worker", "worker"),
            ("agent-config-reviewer", "reviewer"),
            ("agent-config-utility", "utility"),
            ("agent-config-default", "main"),
        ],
    },
    Primary {
        name: "settings",
        listed: true,
        runs: Some("config"),
        aliases: &["config"],
        summary: "Change how teff works",
        keywords: &["config", "configure", "option", "preference", "search", "toml", "key"],
        children: &SETTINGS,
        old: &[
            ("harness", "harness"),
            ("cache", "cache"),
            ("hooks", "hooks"),
            ("output-style", "output"),
            ("output-style-efficient", "output"),
            ("output-style-descriptive", "output"),
            ("workflow-global", "workflow"),
        ],
    },
    Primary {
        name: "compact",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Shrink the context now",
        keywords: &["shrink", "summarize", "context", "tokens"],
        children: &[],
        old: &[],
    },
    Primary {
        name: "providers",
        listed: true,
        runs: Some("provider"),
        aliases: &["login", "provider"],
        summary: "Connect model providers",
        keywords: &["login", "key", "token", "secret", "api", "account", "decision"],
        children: &PROVIDERS,
        old: &[("provider", "")],
    },
    Primary {
        name: "agents",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Running agents and replies",
        keywords: &["subagent", "orchestrator", "reply", "stop", "batch", "direct", "worker"],
        children: &AGENTS,
        old: &[],
    },
    Primary {
        name: "context",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "What fills the context, and the cost",
        keywords: &["tokens", "window", "usage", "cost", "budget", "stats"],
        children: &CONTEXT,
        old: &[("usage", "usage")],
    },
    Primary {
        name: "permissions",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "What teff may do without asking",
        keywords: &["approve", "approval", "rules", "mode", "allow", "deny", "yolo"],
        children: &PERMISSIONS,
        old: &[],
    },
    Primary {
        name: "memory",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "What teff remembers here",
        keywords: &["memories", "remember", "compile", "sot", "notes"],
        children: &MEMORY,
        old: &[],
    },
    Primary {
        name: "skills",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Show and hide skills",
        keywords: &["skill", "hide", "show", "browse", "invoke"],
        children: &SKILLS,
        old: &[],
    },
    Primary {
        name: "mcp",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "MCP servers and their tools",
        keywords: &["server", "tool", "add", "remove", "protocol"],
        children: &MCP,
        old: &[],
    },
    Primary {
        name: "workflow",
        listed: true,
        runs: Some("waves"),
        aliases: &[],
        summary: "Waves, gate, git and branches",
        keywords: &["wave", "gate", "git", "branch", "neverprune", "plan"],
        children: &WORKFLOW,
        old: &[],
    },
    Primary {
        name: "handoff",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Write notes for the next session",
        keywords: &["notes", "document", "next", "session"],
        children: &[],
        old: &[],
    },
    Primary {
        name: "help",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Keys, commands and a health check",
        keywords: &["keys", "shortcut", "doctor", "health", "commands", "usage"],
        children: &HELP,
        old: &[],
    },
    Primary {
        name: "quit",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "End teff",
        keywords: &["exit", "end", "close", "leave"],
        children: &[],
        old: &[("exit", "")],
    },
    Primary {
        name: "session",
        listed: false,
        runs: None,
        aliases: &[],
        summary: "Start, resume, compact or end a session",
        keywords: &["new", "clear", "restart", "history", "exit", "resume"],
        children: &SESSION,
        old: &[],
    },
];

/// Commands only the user may run: no list, help text or transcript names them (ADR 0037).
const USER_ONLY: [&str; 1] = ["wipe-credentials"];

pub fn is_user_only(name: &str) -> bool {
    USER_ONLY.contains(&name)
}

/// The table, in list order. The first call checks the 60 character limit of every summary.
pub fn table() -> &'static [Primary] {
    static CHECKED: Once = Once::new();
    CHECKED.call_once(|| {
        for p in &TABLE {
            assert!(p.summary.chars().count() <= 60, "the summary of /{} is longer than 60 characters", p.name);
            for c in p.children {
                assert!(
                    c.summary.chars().count() <= 60,
                    "the summary of /{} {} is longer than 60 characters",
                    p.name,
                    c.name
                );
            }
        }
    });
    &TABLE
}

/// The primary `name` is the name or an alias of.
pub fn find(name: &str) -> Option<&'static Primary> {
    table().iter().find(|p| !name.is_empty() && p.is_named(name))
}

/// `primary-child` or `primary:child` as one primary and the child it lists (the longest
/// primary name wins).
pub fn split(name: &str) -> Option<(&'static Primary, &'static Child)> {
    table()
        .iter()
        .flat_map(|p| std::iter::once(p.name).chain(p.aliases.iter().copied()).map(move |n| (p, n)))
        .filter_map(|(p, n)| {
            let rest = name.strip_prefix(n)?;
            let rest = rest.strip_prefix(['-', ':'])?;
            Some((n.len(), p, p.child(rest)?))
        })
        .max_by_key(|(len, ..)| *len)
        .map(|(_, p, c)| (p, c))
}

/// Where `name` sits in one primary: `Some(None)` for the primary itself.
fn place_in(p: &'static Primary, name: &str) -> Option<Option<&'static Child>> {
    if let Some((_, child_name)) = p.old.iter().find(|(old, _)| *old == name) {
        return Some(p.child(child_name));
    }
    for c in p.children {
        if let Route::To { target, join, .. } = c.route {
            let glued = join && name.strip_prefix(target).and_then(|r| r.strip_prefix('-')).is_some_and(|r| !r.is_empty());
            if target == name || glued {
                return Some(Some(c));
            }
        }
    }
    (p.runs() == name && p.name != name).then_some(None)
}

/// Where the registered command `name` sits in the table: the primary, with the child it now
/// belongs to (`None` for the primary itself). A listed command wins over an unlisted one.
pub fn place_of(name: &str) -> Option<(&'static Primary, Option<&'static Child>)> {
    [true, false]
        .into_iter()
        .flat_map(|listed| table().iter().filter(move |p| p.listed == listed))
        .find_map(|p| place_in(p, name).map(|c| (p, c)))
}

const WORKFLOW_TABS: &[(&str, &str)] =
    &[("Waves", "workflow waves"), ("Gate", "workflow gate"), ("Git", "workflow git"), ("Branches", "workflow branches")];
const MEMORY_TABS: &[(&str, &str)] = &[("Memories", "memory"), ("Keywords", "memory keywords")];
const HELP_TABS: &[(&str, &str)] = &[("Keys", "help keys"), ("Commands", "help commands"), ("Health", "help health")];
const CONTEXT_TABS: &[(&str, &str)] =
    &[("Session", "context session"), ("Project", "context project"), ("Everything", "context everything")];

/// The tab set a menu id belongs to, with the place of the menu in it.
fn tab_set(menu: &str) -> Option<(&'static [(&'static str, &'static str)], usize)> {
    match menu {
        "screen-waves" => Some((WORKFLOW_TABS, 0)),
        "gate" => Some((WORKFLOW_TABS, 1)),
        "screen-git" => Some((WORKFLOW_TABS, 2)),
        "screen-branches" => Some((WORKFLOW_TABS, 3)),
        "memory" => Some((MEMORY_TABS, 0)),
        "sot" => Some((MEMORY_TABS, 1)),
        "screen-help-keys" => Some((HELP_TABS, 0)),
        "screen-help" => Some((HELP_TABS, 1)),
        "screen-doctor" => Some((HELP_TABS, 2)),
        _ => None,
    }
}

// [SOT:cmd:tabs] The tabs a menu shows when it names none of its own, keyed by menu id; none for any other menu.
pub fn tabs(menu: &str) -> Vec<MenuTab> {
    tab_set(menu)
        .map(|(set, _)| set.iter().map(|(label, run)| MenuTab { label: (*label).into(), run: (*run).into() }).collect())
        .unwrap_or_default()
}

/// The place of the menu `menu` among its tabs; 0 for a menu with none.
pub fn tab_at(menu: &str) -> usize {
    tab_set(menu).map_or(0, |(_, at)| at)
}

/// The tabs of the stats screen: its scope, `at` the open one.
pub fn context_tabs() -> Vec<MenuTab> {
    CONTEXT_TABS.iter().map(|(label, run)| MenuTab { label: (*label).into(), run: (*run).into() }).collect()
}

/// `session new` for a child, `model` for a primary: how the user would type the row.
pub fn typed(primary: &Primary, child: Option<&Child>) -> String {
    match child {
        Some(c) => format!("{} {}", primary.name, c.name),
        None => primary.name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_keeps_its_order_limits_and_keyword_counts() {
        let names: Vec<&str> = table().iter().map(|p| p.name).collect();
        assert_eq!(
            names,
            [
                "new", "resume", "rename", "model", "settings", "compact", "providers", "agents", "context",
                "permissions", "memory", "skills", "mcp", "workflow", "handoff", "help", "quit", "session"
            ]
        );
        assert_eq!(table().iter().filter(|p| p.listed).count(), 17);
        for p in table() {
            assert!((3..=8).contains(&p.keywords.len()), "{}", p.name);
            for c in p.children {
                assert!(c.summary.chars().count() <= 60 && (3..=8).contains(&c.keywords.len()), "{} {}", p.name, c.name);
            }
            for k in p.keywords.iter().chain(p.children.iter().flat_map(|c| c.keywords)) {
                assert_eq!(*k, k.to_lowercase());
            }
            for (_, child_name) in p.old {
                assert!(child_name.is_empty() || p.child(child_name).is_some(), "{}: {child_name}", p.name);
            }
        }
    }

    #[test]
    fn split_takes_the_longest_primary_and_a_listed_child() {
        assert_eq!(split("session-new").map(|(p, c)| (p.name, c.name)), Some(("session", "new")));
        assert_eq!(split("config:models").map(|(p, c)| (p.name, c.name)), Some(("settings", "models")));
        assert!(split("session-newx").is_none() && split("session-").is_none() && split("sessions-new").is_none());
    }

    #[test]
    fn place_of_names_the_row_an_old_name_belongs_to() {
        let at = |n: &str| place_of(n).map(|(p, c)| typed(p, c));
        assert_eq!(at("clear").as_deref(), Some("new"));
        assert_eq!(at("config").as_deref(), Some("settings"));
        assert_eq!(at("agent-config").as_deref(), Some("model"));
        assert_eq!(at("neverprune-true").as_deref(), Some("workflow neverprune"));
        assert_eq!(at("orchestrator-kill").as_deref(), Some("agents stop"));
        assert_eq!(at("stats").as_deref(), Some("context stats"));
        assert_eq!(at("mode").as_deref(), Some("permissions mode"));
        assert_eq!(at("doctor").as_deref(), Some("help doctor"));
        assert_eq!(at("exit").as_deref(), Some("quit"));
        assert_eq!(at("shell"), None);
        assert_eq!(at("model"), None);
    }

    #[test]
    fn a_menu_has_the_tabs_of_its_set() {
        let labels = |m: &str| tabs(m).into_iter().map(|t| t.label).collect::<Vec<_>>();
        assert_eq!(labels("gate"), ["Waves", "Gate", "Git", "Branches"]);
        assert_eq!(labels("sot"), ["Memories", "Keywords"]);
        assert_eq!(labels("screen-doctor"), ["Keys", "Commands", "Health"]);
        assert!(tabs("workflow").is_empty() && tabs("resume").is_empty());
        assert_eq!((tab_at("screen-branches"), tab_at("sot"), tab_at("workflow")), (3, 1, 0));
    }
}
