//! The 12 primary commands, their children and keywords: the one table that gives a typed name
//! its meaning. No command file renames itself; `Registry::route` reads this table.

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

const fn to(target: &'static str) -> Route {
    Route::To { target, args: "", join: false }
}

const MODEL: [Child; 7] = [
    child("main", "The model every role uses unless it sets its own", &["default", "all", "every", "base"], Route::Pass),
    child("orchestrator", "The model that plans and talks to you", &["plan", "lead", "chat", "main"], Route::Pass),
    child("implementor", "The model that writes the code", &["code", "write", "build", "edit"], Route::Pass),
    child("worker", "The model for small delegated tasks", &["task", "delegate", "subagent", "cheap"], Route::Pass),
    child("reviewer", "The model that reviews and judges the work", &["review", "judge", "critic", "grader"], Route::Pass),
    child("utility", "The model for titles, summaries and memory", &["title", "summary", "memory", "compile"], Route::Pass),
    child("decision", "How decisions are judged: source and mode", &["judge", "decision", "source", "cascade"], Route::Pass),
];

const SETTINGS: [Child; 6] = [
    child("models", "Models and their effort", &["model", "effort", "provider", "role"], Route::Pass),
    child("harness", "What teff adds around the model, one toggle each", &["rtk", "harness", "compression", "toggle"], Route::Pass),
    child("output", "Output style and how much teff prints", &["style", "verbose", "efficient", "descriptive"], Route::Pass),
    child("workflow", "Roles, routing, gate and checks", &["roles", "routing", "gate", "checks", "project"], Route::Pass),
    child("cache", "Prompt caching per agent type", &["cache", "prompt", "ttl", "tokens"], Route::Pass),
    child("hooks", "Hooks and their last result", &["hook", "script", "event", "template"], Route::Pass),
];

const SESSION: [Child; 5] = [
    child("new", "Start a fresh session", &["new", "clear", "fresh", "restart"], to("new")),
    child("resume", "Reopen an earlier session", &["resume", "history", "open", "previous"], to("resume")),
    child("compact", "Compact the context now", &["compact", "shrink", "summarize", "context"], to("compact")),
    child("handoff", "Write a handoff document", &["handoff", "notes", "document", "next"], to("handoff")),
    child("quit", "End the session", &["quit", "exit", "end", "close"], to("quit")),
];

const CONTEXT: [Child; 3] = [
    child("usage", "What fills the context window", &["usage", "window", "tokens", "fill"], Route::Bare),
    child("budget", "Show spend, output caps and cache health", &["budget", "spend", "limit", "cost"], to("budget")),
    child("stats", "Spend, cache, calls and speed by scope and window", &["stats", "spend", "cache", "speed", "calls"], to("stats")),
];

const AGENTS: [Child; 6] = [
    child("list", "Running and queued agents", &["list", "running", "queued", "status"], Route::Bare),
    child("orchestrator", "List or switch orchestrator sessions", &["orchestrator", "switch", "session", "list"], to("orchestrator")),
    child("stop", "Remove an orchestrator session", &["stop", "kill", "remove", "orchestrator"], to("orchestrator-kill")),
    child("reply", "Answer an agent's open message", &["reply", "answer", "message", "mailbox"], to("reply")),
    child("batch", "Run a file of independent tasks as one batch", &["batch", "tasks", "queue", "file"], to("batch")),
    child("direct", "Run a prompt without the planning question", &["direct", "prompt", "skip", "bypass"], to("direct")),
];

const WORKFLOW: [Child; 5] = [
    child("waves", "The wave plan and each wave's state", &["waves", "plan", "state", "progress"], to("waves")),
    child("gate", "Gate bands, decisions, calibration, routing", &["gate", "verdict", "evidence", "check"], to("gate")),
    child("git", "Show branch, changes and git policy", &["git", "branch", "policy", "changes"], to("git")),
    child("branches", "List local branches with owner and neverprune", &["branches", "owner", "prune", "ahead"], to("branches")),
    child(
        "neverprune",
        "Keep a branch from pruning: true or false",
        &["neverprune", "protect", "branch", "prune"],
        Route::To { target: "neverprune", args: "", join: true },
    ),
];

const MEMORY: [Child; 3] = [
    child("show", "Browse the project's compiled memories", &["memory", "browse", "list", "search"], Route::Open),
    child("compile", "Compile decisions and failed turns into memories", &["compile", "decisions", "turns", "learn"], to("compile-memory")),
    child("sot", "Edit the project's source-of-truth keywords", &["sot", "source", "truth", "vocabulary"], to("sot")),
];

const SKILLS: [Child; 3] = [
    child("browse", "List every skill", &["skills", "list", "browse", "all"], Route::Pass),
    child("hide", "Hide a skill from the next session", &["hide", "disable", "off", "skill"], Route::Pass),
    child("show", "Show a hidden skill again", &["show", "enable", "on", "skill"], Route::Pass),
];

const MCP: [Child; 3] = [
    child("add", "Add an MCP server", &["add", "server", "new", "connect"], Route::Pass),
    child("remove", "Remove an MCP server", &["remove", "delete", "server", "disconnect"], Route::Pass),
    child("list", "List servers and toggle their tools", &["list", "servers", "tools", "toggle"], Route::Bare),
];

const PROVIDERS: [Child; 5] = [
    child("add", "Add a provider and its API key", &["add", "key", "login", "new"], Route::Pass),
    child("check", "Check that a provider answers", &["check", "test", "ping", "key"], Route::Pass),
    child("remove", "Remove a provider and its key", &["remove", "delete", "logout", "key"], Route::Pass),
    child("decisions", "Choose the typed-decision source and its key", &["decisions", "judge", "source"], to("providers-decisions")),
    child("wipe-credentials", "Delete every stored key and custom provider", &["wipe", "erase", "credentials", "keys", "secret"], to("wipe-credentials")),
];

const PERMISSIONS: [Child; 2] = [
    child("mode", "Show or set the permission mode", &["mode", "manual", "auto", "yolo"], to("mode")),
    child("rules", "List and edit learned approvals", &["rules", "approvals", "learned", "allow", "deny"], Route::Bare),
];

const HELP: [Child; 2] = [
    child("keys", "The keys and what they do", &["keys", "shortcuts", "keyboard", "bindings"], Route::Pass),
    child("doctor", "Check the installation and project", &["doctor", "health", "check", "install"], to("doctor")),
];

// [SOT:cmd:primaries] the 12 primaries in list order, each with its children, keywords and old names.
static TABLE: [Primary; 12] = [
    Primary {
        name: "model",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Choose the main and role models",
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
        summary: "Search and change settings",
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
        name: "session",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Start, resume, compact or end a session",
        keywords: &["new", "clear", "restart", "history", "exit", "resume"],
        children: &SESSION,
        old: &[("clear", "new")],
    },
    Primary {
        name: "context",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "What fills the context window and what it costs",
        keywords: &["tokens", "window", "usage", "cost", "budget", "stats"],
        children: &CONTEXT,
        old: &[],
    },
    Primary {
        name: "agents",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Running agents, orchestrators and replies",
        keywords: &["subagent", "orchestrator", "reply", "stop", "batch", "direct", "worker"],
        children: &AGENTS,
        old: &[],
    },
    Primary {
        name: "workflow",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Waves, gates, git rules and branches",
        keywords: &["wave", "gate", "git", "branch", "neverprune", "plan"],
        children: &WORKFLOW,
        old: &[],
    },
    Primary {
        name: "memory",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "What teff remembers about this project",
        keywords: &["memories", "remember", "compile", "sot", "notes"],
        children: &MEMORY,
        old: &[],
    },
    Primary {
        name: "skills",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Browse, hide and show skills",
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
        name: "providers",
        listed: true,
        runs: Some("provider"),
        aliases: &["login", "provider"],
        summary: "Providers, API keys and the decision source",
        keywords: &["login", "key", "token", "secret", "api", "account", "decision"],
        children: &PROVIDERS,
        old: &[("provider", "")],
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
        name: "help",
        listed: true,
        runs: None,
        aliases: &[],
        summary: "Commands, keys and health checks",
        keywords: &["keys", "shortcut", "doctor", "health", "commands", "usage"],
        children: &HELP,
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

/// Where the registered command `name` sits in the table: the primary, with the child it now
/// belongs to (`None` for the primary itself).
pub fn place_of(name: &str) -> Option<(&'static Primary, Option<&'static Child>)> {
    for p in table() {
        if p.runs() == name && p.name != name {
            return Some((p, None));
        }
        if let Some((_, child_name)) = p.old.iter().find(|(old, _)| *old == name) {
            return Some((p, p.child(child_name)));
        }
        for c in p.children {
            if let Route::To { target, join, .. } = c.route {
                let glued = join && name.strip_prefix(target).and_then(|r| r.strip_prefix('-')).is_some_and(|r| !r.is_empty());
                if target == name || glued {
                    return Some((p, Some(c)));
                }
            }
        }
    }
    None
}

/// The tabs a menu shows when it names none of its own; none for any menu yet.
pub fn tabs(_menu: &str) -> Vec<MenuTab> {
    Vec::new()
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
            ["model", "settings", "session", "context", "agents", "workflow", "memory", "skills", "mcp", "providers", "permissions", "help"]
        );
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
        assert_eq!(at("clear").as_deref(), Some("session new"));
        assert_eq!(at("config").as_deref(), Some("settings"));
        assert_eq!(at("agent-config").as_deref(), Some("model"));
        assert_eq!(at("neverprune-true").as_deref(), Some("workflow neverprune"));
        assert_eq!(at("orchestrator-kill").as_deref(), Some("agents stop"));
        assert_eq!(at("shell"), None);
        assert_eq!(at("model"), None);
    }
}
