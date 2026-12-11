//! The one settings index `/settings` searches and the `/` list draws its `Setting` rows from.

use std::collections::HashSet;
use std::sync::LazyLock;

use crate::config::schema::{Key, Registry, path_matches};
use crate::protocol::{CommandInfo, CommandKind};

/// The categories in index order; `general` holds every other key.
pub const CATEGORIES: [&str; 7] = ["models", "harness", "output", "workflow", "cache", "hooks", "general"];

/// The chips of the `/settings` screen: `all`, then the categories.
pub const CHIPS: [&str; 8] = ["all", "models", "harness", "output", "workflow", "cache", "hooks", "general"];

/// How well a setting matches a query: 0 is best (see `rank`).
pub type Tier = u8;

/// One setting as the screen and the popup see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    /// The schema path; a template key keeps its `*` segments.
    pub key: String,
    pub title: String,
    pub category: &'static str,
    pub description: String,
    /// Lower-case words people look for (hand-written keys only).
    pub keywords: Vec<String>,
    pub default_text: String,
    /// The allowed values as text (`low|medium|high`, `1-16`); empty for free text.
    pub values: String,
}

/// Hand-written titles and keywords: (key or `*` pattern, title, space-separated keywords).
pub const HAND: &[(&str, &str, &str)] = &[
    ("workflow.roles.default", "Main model", "main default primary chat agent model"),
    ("workflow.roles.orchestrator", "Orchestrator model", "orchestrator planner lead coordinator model"),
    ("workflow.roles.implementor", "Implementor model", "implementor coder builder writer model"),
    ("workflow.roles.worker", "Worker model", "worker subagent helper cheap model"),
    ("workflow.roles.reviewer", "Reviewer model", "reviewer review checker code model"),
    ("workflow.roles.utility", "Utility model", "utility small cheap summary helper model"),
    ("workflow.roles.judge", "Judge model", "judge reviewer critic grader evaluator decision model"),
    ("workflow.effort.orchestrator", "Orchestrator effort", "effort thinking reasoning depth orchestrator"),
    ("workflow.effort.implementor", "Implementor effort", "effort thinking reasoning depth implementor"),
    ("workflow.effort.worker", "Worker effort", "effort thinking reasoning depth worker"),
    ("workflow.effort.reviewer", "Reviewer effort", "effort thinking reasoning depth reviewer"),
    ("workflow.effort.utility", "Utility effort", "effort thinking reasoning depth utility"),
    ("judge.mode", "Decision judge", "judge reviewer critic grader evaluator decision auto remote"),
    ("judge.jev_gateway", "Decision judge gateway", "judge reviewer critic grader decision provider endpoint"),
    ("judge.consent.google", "Decision judge may leave this machine", "judge remote privacy cards decision upload"),
    ("judge.cascade", "Decision judge cascade", "judge cascade unsure reviewer decision fallback"),
    ("judge.timeout_ms", "Decision judge timeout", "judge timeout wait slow decision milliseconds"),
    ("providers.*.key_env", "API key source", "provider login token secret api key environment"),
    ("providers.*.rpm", "Provider request rate", "provider rate limit requests minute throttle"),
    ("providers.*.window", "Provider plan window", "provider plan window quota reset subscription"),
    ("providers.*.headers.*", "Provider header", "provider header authorization extra request"),
    ("harness.rtk", "RTK shell rewrite", "rtk shell output reduce rewrite tokens"),
    ("harness.cut", "Cut long output", "cut trim output shell tool tokens cap"),
    ("harness.read_trim", "Trim repeated file reads", "read trim file outline unchanged tokens"),
    ("harness.search_shape", "Shape search results", "search grep collapse results tokens"),
    ("harness.stubs", "Stub old tool results", "stub blob tool results old tokens"),
    ("harness.compaction", "Compact before rotating", "compaction compact history summary rotate context"),
    ("harness.memory_inject", "Inject memories", "memory inject recall retrieve notes context"),
    ("harness.prompt.output_rules", "Prompt: output rules", "prompt output rules style system instructions"),
    ("harness.prompt.instructions", "Prompt: instruction files", "prompt instructions agents md project files"),
    ("harness.prompt.sot", "Prompt: source of truth", "prompt sot vocabulary source truth tags"),
    ("harness.prompt.skills_index", "Prompt: skill index", "prompt skills index enabled list"),
    ("harness.prompt.memory", "Prompt: memories", "prompt memory memories retrieved notes"),
    ("harness.prompt.turn_state", "Prompt: turn state", "prompt turn state clock agents time"),
    ("general.output_style", "Output style", "style terse verbose efficient descriptive replies length"),
    ("workflow.output_style", "Workflow output style", "style terse verbose efficient descriptive replies"),
    ("general.update_check", "Update check", "update upgrade version release check startup"),
    ("general.clear_on_start", "Clear screen at start", "clear screen start launch history scrollback"),
    ("general.clear_scrollback", "Clear scrollback at start", "clear scrollback history launch erase terminal"),
    ("general.resize_settle_ms", "Resize settle time", "resize redraw window size flicker settle"),
    ("general.screen", "Screen", "screen alternate inline full frame"),
    ("index.enabled", "Code index", "index code symbols graph search project"),
    ("index.max_files", "Code index file limit", "index files limit large folder skip"),
    ("subagents.max", "Most subagents at once", "subagents parallel concurrent workers limit"),
    ("orchestrators.ttl", "Orchestrator session lifetime", "orchestrator session ttl stopped reachable lifetime"),
    ("cache.enabled", "Prompt caching", "cache caching prompt prefix cost tokens"),
    ("cache.ttl", "Cache lifetime", "cache ttl lifetime expire minutes hour"),
    ("cache.breakpoints", "Cache breakpoints", "cache breakpoints tools system prefix placement"),
    ("cache.min_prefix_tokens", "Cache minimum prefix", "cache minimum prefix tokens smallest size"),
    ("hooks.event", "Hook event", "hook event trigger start tool prompt"),
    ("hooks.match", "Hook match", "hook match pattern tool command filter"),
    ("hooks.run", "Hook command", "hook run command script shell execute"),
    ("hooks.agent", "Hook agent", "hook agent boundary scribe start"),
    ("hooks.timeout_ms", "Hook timeout", "hook timeout stopped slow milliseconds"),
    ("hooks.fail_closed", "Hook fails closed", "hook fail closed deny crash timeout block"),
    ("context.compact_at", "Compact at", "compact context window share history summary"),
    ("context.compact_hard", "Hard compact at", "compact hard context window share log"),
    ("context.memory_budget", "Memory budget", "memory budget tokens injected turn recall"),
    ("context.shell_output_max", "Shell output limit", "shell bang bash terminal output characters limit"),
    ("context.stub_after_turns", "Stub tool results after", "stub turns tool results old context"),
    ("mcp.servers.*.enabled", "MCP server on", "mcp server enabled tools connect"),
    ("mcp.servers.*.command", "MCP server command", "mcp server command stdio start program"),
    ("mcp.servers.*.url", "MCP server URL", "mcp server url http endpoint remote"),
    ("mcp.servers.*.default", "MCP default permission", "mcp default permission allow ask deny tools"),
    ("mcp.servers.*.allow", "MCP allowed tools", "mcp allow allowed tools without asking"),
    ("workflow.output.narration", "Narration between tool calls", "narration commentary chatter tools between talk"),
    ("workflow.budget.session_usd", "Session budget", "budget cost money dollars limit spend"),
    ("workflow.checks.test_at_end", "Run tests at the end", "tests end affected full checks verify"),
    ("workflow.review.when", "When to review", "review reviewer when diff check timing"),
    ("workflow.agents.deviation_judge", "Deviation judge", "deviation judge decision agents reviewer ask"),
    ("workflow.git.push", "Push to the remote", "git push remote upload branch publish"),
    ("workflow.git.commit", "Commit changes", "git commit changes save branch history"),
    ("workflow.waves.enabled", "Waves", "waves units parallel batches plan gate"),
    ("workflow.ci.provider", "CI provider", "ci provider github circleci jenkins pipeline"),
];

/// The category of a settings key.
pub fn category_of(key: &str) -> &'static str {
    let head = key.split('.').next().unwrap_or("");
    if key.contains("output_style") {
        "output"
    } else if key.starts_with("workflow.roles.")
        || key.starts_with("workflow.effort.")
        || key.starts_with("judge.")
        || head == "providers"
    {
        "models"
    } else if head == "harness" {
        "harness"
    } else if key.starts_with("workflow.cache.") || head == "cache" {
        "cache"
    } else if head == "hooks" {
        "hooks"
    } else if head == "workflow" {
        "workflow"
    } else {
        "general"
    }
}

fn hand_for(key: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    HAND.iter().find(|h| h.0 == key).or_else(|| HAND.iter().find(|h| h.0.contains('*') && path_matches(h.0, key)))
}

/// A title made from the key: the last two segments (`*` left out), `_` as a space, capitalised.
fn derived_title(key: &str) -> String {
    let parts: Vec<&str> = key.split('.').filter(|p| !p.is_empty() && *p != "*").collect();
    let tail = &parts[parts.len().saturating_sub(2)..];
    let text = tail.join(" ").replace('_', " ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// [SOT:settings:index] the human title of any key: the hand-written one, else made from the key.
pub fn title(key: &str) -> String {
    hand_for(key).map_or_else(|| derived_title(key), |h| h.1.to_string())
}

fn default_text(key: &Key) -> String {
    match &key.default {
        None => String::new(),
        Some(toml::Value::String(s)) => s.clone(),
        Some(toml::Value::Array(items)) => items
            .iter()
            .map(|i| i.as_str().map_or_else(|| i.to_string(), str::to_string))
            .collect::<Vec<_>>()
            .join(", "),
        Some(other) => other.to_string(),
    }
}

fn values_text(key: &Key) -> String {
    key.range.map(str::to_string).or_else(|| key.kind.0.label()).unwrap_or_default()
}

fn make(key: &Key) -> Setting {
    let hand = hand_for(key.path);
    Setting {
        key: key.path.to_string(),
        title: title(key.path),
        category: category_of(key.path),
        description: key.doc.to_string(),
        keywords: hand.map(|h| h.2.split_whitespace().map(str::to_string).collect()).unwrap_or_default(),
        default_text: default_text(key),
        values: values_text(key),
    }
}

static INDEX: LazyLock<Vec<Setting>> = LazyLock::new(|| {
    let mut seen = HashSet::new();
    let mut all: Vec<Setting> = Registry::shared()
        .all()
        .iter()
        .filter(|k| !k.hidden && seen.insert(k.path))
        .map(make)
        .collect();
    all.sort_by_key(|s| (CATEGORIES.iter().position(|c| *c == s.category), s.key.clone()));
    all
});

/// Every non-hidden schema key, in category order then key order.
pub fn all() -> Vec<Setting> {
    INDEX.clone()
}

/// The entry for a key: a concrete key (`providers.acme.key_env`) finds its template row. A key
/// the index leaves out (a hidden one, one the schema lacks) gets an entry made on the spot.
pub fn for_key(key: &str) -> Setting {
    let path = Registry::shared().get(key).map_or(key, |k| k.path);
    if let Some(found) = INDEX.iter().find(|s| s.key == path) {
        return found.clone();
    }
    match Registry::shared().get(key) {
        Some(k) => make(k),
        None => Setting {
            key: key.to_string(),
            title: title(key),
            category: category_of(key),
            description: String::new(),
            keywords: Vec::new(),
            default_text: String::new(),
            values: String::new(),
        },
    }
}

/// Words of a text, split at whitespace, `.`, `_` and `-`, lower-case.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-'))
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

// [SOT:settings:index] how well `setting` answers `query`; `None` is no match. An empty query
// matches everything at tier 0, so a stable sort keeps the index order.
pub fn rank(setting: &Setting, query: &str, value_text: &str) -> Option<Tier> {
    let q = query.trim().to_lowercase();
    let q_words = words(&q);
    if q_words.is_empty() {
        return Some(0);
    }
    if q == setting.title.to_lowercase() || q == setting.key.to_lowercase() {
        return Some(0);
    }
    let title_words = words(&setting.title);
    if q_words.iter().all(|w| title_words.contains(w)) {
        return Some(1);
    }
    if title_words.join(" ").contains(&q_words.join(" ")) {
        return Some(2);
    }
    if q_words.iter().all(|w| setting.keywords.iter().any(|k| k.starts_with(w.as_str()))) {
        return Some(3);
    }
    let description = setting.description.to_lowercase();
    if q_words.iter().all(|w| description.contains(w.as_str())) {
        return Some(4);
    }
    if value_text.to_lowercase().contains(&q) {
        return Some(5);
    }
    None
}

// [SOT:settings:index] the settings rows of the `/` list: one per key without a `*` segment.
pub fn command_rows() -> Vec<CommandInfo> {
    INDEX
        .iter()
        .filter(|s| !s.key.split('.').any(|p| p == "*"))
        .map(|s| {
            let mut row = CommandInfo::new(&s.key, s.category);
            row.kind = CommandKind::Setting;
            let mut keywords = words(&s.title);
            keywords.extend(s.keywords.iter().cloned());
            row.keywords = keywords;
            row
        })
        .collect()
}
