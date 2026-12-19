//! `config.toml` (plan section 14): typed tables and per-file parsing.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::merge::{Parsed, normalise_path, parse_error, strip_unknown};
use super::{ConfigError, Result, removed, renamed, to_json};

/// Arrays that concatenate global then project instead of replacing.
pub(crate) const CONCAT: [&str; 2] = ["hooks", "permissions.deny"];

/// Key names under `providers` that would hold a literal secret.
const SECRET_KEYS: [&str; 3] = ["api_key", "key", "token"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub subagents: Subagents,
    pub orchestrators: Orchestrators,
    #[serde(with = "providers_serde")]
    pub providers: BTreeMap<String, Provider>,
    /// `[judge]`: the decision layer and its sources.
    pub judge: JudgeConfig,
    pub context: Context,
    pub memory: MemoryConfig,
    pub plan: PlanConfig,
    pub permissions: Permissions,
    pub routing: Routing,
    pub mcp: McpServers,
    pub hooks: Vec<Hook>,
    /// `[cache]`: prompt caching for every agent type.
    pub cache: CacheSettings,
    /// `[harness]`: per-session harness toggles (ADR 0030).
    pub harness: Harness,
    /// `[index]`: the project code index (symbols and call graph).
    pub index: IndexConfig,
    /// `[history]`: what is derived from the repository's commits.
    pub history: HistoryConfig,
}

// [SOT:history:reasons_config] Whether a model explains commits, and how much it may spend doing it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReasonsConfig {
    /// `decision` asks the configured decision model; `off` sends nothing.
    pub model: String,
    /// Also ask about commits made before asking started.
    pub backfill: bool,
    /// Most tokens spent on those older commits.
    pub backfill_tokens: u64,
}

impl Default for ReasonsConfig {
    fn default() -> Self {
        ReasonsConfig { model: "decision".into(), backfill: false, backfill_tokens: 20_000 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub reasons: ReasonsConfig,
}

// [SOT:history:events] The repository events that start a history read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexHistory {
    pub on: Vec<String>,
}

impl Default for IndexHistory {
    fn default() -> Self {
        IndexHistory { on: ["start", "commit", "merge", "checkout", "push", "idle"].map(String::from).to_vec() }
    }
}

// [SOT:index:config] Whether the code index is built and the file cap for folders without git.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    pub enabled: bool,
    pub max_files: u64,
    /// Extra exclusion globs, added to `.gitignore`, `.teffignore` and the built-in excludes.
    pub exclude: Vec<String>,
    /// Languages to index; empty means every supported language.
    pub languages: Vec<String>,
    /// Several operations in one `code` call and `read` by symbol; off until measured.
    pub nav_tools: bool,
    /// Most candidate files listed at the start of a request; 0 lists none.
    pub candidates: u32,
    /// When the index is built: `start` at session open, or `touch` on the first file used.
    pub when: String,
    /// Symbol ids print with a `sym:` prefix; off until measured.
    pub typed_ids: bool,
    /// `[index.history]`: when the commit history is read.
    pub history: IndexHistory,
}

impl Default for IndexConfig {
    fn default() -> Self {
        IndexConfig { enabled: true, max_files: 20_000, exclude: Vec::new(), languages: Vec::new(), nav_tools: false, candidates: 0, when: "start".into(), typed_ids: false, history: IndexHistory::default() }
    }
}

// [SOT:harness:controls] Per-session harness toggles; every one on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Harness {
    pub rtk: bool,
    /// Keeps the RTK that teff installed current.
    pub rtk_update: bool,
    pub cut: bool,
    pub read_trim: bool,
    pub search_shape: bool,
    pub stubs: bool,
    pub compaction: bool,
    pub memory_inject: bool,
    pub prompt: PromptBlocks,
}

impl Default for Harness {
    fn default() -> Self {
        Harness {
            rtk: true,
            rtk_update: true,
            cut: true,
            read_trim: true,
            search_shape: true,
            stubs: true,
            compaction: true,
            memory_inject: true,
            prompt: PromptBlocks::default(),
        }
    }
}

impl Harness {
    /// Only controls differing from their default, with prompt controls nested under `prompt`.
    pub fn overrides(self) -> Value {
        let mut value = serde_json::to_value(self).expect("boolean controls serialize");
        if let Some(object) = value.as_object_mut() {
            if let Some(Value::Object(prompt)) = object.get_mut("prompt") {
                prompt.retain(|_, value| value != &Value::Bool(true));
            }
            object.retain(|_, value| value != &Value::Bool(true) && value != &serde_json::json!({}));
        }
        value
    }
}

/// Which system prompt blocks are rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptBlocks {
    pub output_rules: bool,
    pub instructions: bool,
    pub sot: bool,
    pub skills_index: bool,
    pub memory: bool,
    pub turn_state: bool,
}

impl Default for PromptBlocks {
    fn default() -> Self {
        PromptBlocks { output_rules: true, instructions: true, sot: true, skills_index: true, memory: true, turn_state: true }
    }
}

/// The live harness toggles of one session, shared by the engine and every tool call.
#[derive(Clone, Debug, Default)]
pub struct HarnessCell(std::sync::Arc<std::sync::RwLock<Harness>>);

impl HarnessCell {
    pub fn new(h: Harness) -> Self {
        HarnessCell(std::sync::Arc::new(std::sync::RwLock::new(h)))
    }

    /// The current toggles, by value.
    pub fn get(&self) -> Harness {
        *self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, h: Harness) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = h;
    }
}

/// Prompt-caching keys (`[cache]` in `config.toml`, `cache.<agent>` in `workflow.json`); an
/// unset key falls through to the next level (`config::cache::resolve`). Values are checked by
/// their `config::rules` rows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheSettings {
    pub enabled: Option<bool>,
    /// `5m` or `1h`.
    pub ttl: Option<String>,
    /// `auto`, `tools`, `tools+system` or `off`.
    pub breakpoints: Option<String>,
    pub min_prefix_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputStyle {
    #[default]
    Efficient,
    Descriptive,
}

/// Which screen the interactive session runs on: the full-frame screen or the inline one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenKind {
    #[default]
    Full,
    Inline,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub output_style: OutputStyle,
    pub update_check: bool,
    /// Clear the visible screen (scrollback stays) before the welcome box.
    pub clear_on_start: bool,
    /// Also erase the scrollback once at launch; false keeps the earlier history.
    pub clear_scrollback: bool,
    /// Milliseconds the terminal size must be still before one full redraw; 0 redraws at once.
    pub resize_settle_ms: u64,
    /// `full` runs the full-frame screen, `inline` the one on the main screen.
    pub screen: ScreenKind,
}

impl Default for General {
    fn default() -> Self {
        Self {
            output_style: OutputStyle::Efficient,
            update_check: true,
            clear_on_start: true,
            clear_scrollback: true,
            resize_settle_ms: 400,
            screen: ScreenKind::Full,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Subagents {
    pub max: u32,
}

impl Default for Subagents {
    fn default() -> Self {
        Self { max: 3 }
    }
}

/// `[orchestrators]`: how long a stopped orchestrator session stays reachable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Orchestrators {
    /// A duration such as `30m`; see `config::rules::duration_ms`.
    pub ttl: String,
}

impl Default for Orchestrators {
    fn default() -> Self {
        Self { ttl: "30m".into() }
    }
}

pub use teff_gate::judge::JudgeMode;
pub use teff_provider::{ModelSettings as ModelOverride, ProviderSettings as Provider, WireFormat};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanConfig {
    pub enforce: bool,
    pub steps_at: f64,
    /// Milliseconds the depth question may take; 0 = rule score only.
    pub judge_wait_ms: u64,
    pub roles: PlanRoles,
}

impl Default for PlanConfig {
    fn default() -> Self {
        Self { enforce: true, steps_at: 0.12, judge_wait_ms: 1500, roles: PlanRoles::default() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanRoles {
    pub orchestrator: bool,
    pub implementor: bool,
    pub worker: bool,
    pub reviewer: bool,
    pub utility: bool,
}

impl Default for PlanRoles {
    fn default() -> Self {
        Self { orchestrator: true, implementor: true, worker: true, reviewer: false, utility: false }
    }
}

// [SOT:judge:config] The decision layer: which sources may answer, what may leave the machine, and the limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JudgeConfig {
    pub mode: JudgeMode,
    /// `auto`, `google` or `jev`.
    pub source: String,
    /// Which gateway serves Jev: `auto`, `openrouter`, `vercel` or `typesafe`.
    pub provider: String,
    /// Regular expressions removed from cards before they leave the machine.
    pub redact: Vec<String>,
    pub timeout_ms: u64,
    pub batch_timeout_ms: u64,
    pub cooldown_s: u64,
    pub concurrency: u32,
    /// Most `decide` calls in one turn; 0 offers no tool.
    pub decide_per_turn: u32,
    pub context_tokens: u32,
    pub unsure_low: f64,
    pub unsure_high: f64,
    pub cascade: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub google: Option<SourceBand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jev: Option<SourceBand>,
}

impl Default for JudgeConfig {
    fn default() -> Self {
        Self {
            mode: JudgeMode::Auto,
            source: "auto".to_string(),
            provider: "auto".to_string(),
            redact: Vec::new(),
            timeout_ms: 2000,
            batch_timeout_ms: 10_000,
            cooldown_s: 60,
            concurrency: 8,
            decide_per_turn: 3,
            context_tokens: 1500,
            unsure_low: 0.30,
            unsure_high: 0.90,
            cascade: true,
            google: None,
            jev: None,
        }
    }
}

impl JudgeConfig {
    /// `(unsure_low, unsure_high)` of one source, else the starting band.
    pub fn band_for(&self, source: crate::judge_transport::Source) -> (f64, f64) {
        use crate::judge_transport::Source;
        let own = match source {
            Source::Google => self.google,
            Source::Jev => self.jev,
        };
        match own {
            Some(SourceBand { unsure_low: Some(low), unsure_high: Some(high) }) => (low, high),
            _ => (self.unsure_low, self.unsure_high),
        }
    }
}

/// The unsure band of one source; an unset bound falls back to the shared one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceBand {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsure_low: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsure_high: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Context {
    /// Share of the context window.
    pub compact_at: f64,
    /// Share of the window at which the kernel compacts from the log, hard.
    pub compact_hard: f64,
    /// Tokens of memory per turn.
    pub memory_budget: u32,
    /// Characters kept; the rest goes to blobs.
    pub shell_output_max: u32,
    /// Turns after which a long tool result is stubbed by rule.
    pub stub_after_turns: u32,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            compact_at: 0.6,
            compact_hard: 0.90,
            memory_budget: 1500,
            shell_output_max: 4000,
            stub_after_turns: 10,
        }
    }
}

/// `[memory]`: retrieval settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    /// BM25 hits injected unfiltered when no model tier answers.
    pub unfiltered_max: u32,
    /// `[memory.recall]`: the recall index (24/02).
    pub recall: RecallConfig,
    /// `[memory.sources]`: markdown roots indexed as recall sources (24/06).
    pub sources: SourcesConfig,
    /// `[memory.compile]`: automatic compile triggers (24/08).
    pub compile: CompileConfig,
    /// `[memory.archive]`: the N-day archive (24/10).
    pub archive: ArchiveConfig,
    /// Check each answer's claims against the packets the turn recalled (47-13).
    pub support_check: bool,
    /// `[memory.failures]`: the failures view (47-14).
    pub failures: FailuresConfig,
    /// Whether the model sees the memory tool: `auto`, `on_request` or `off` (47-06a).
    pub mode: MemoryMode,
    /// `[memory.sieve]`: the relevance pass point and the question shape (47-09).
    pub sieve: SieveConfig,
    /// Stores of at most this many cards are sieved whole (47-09).
    pub exhaustive_max_cards: u32,
}

/// `[memory.sieve]`: how the sieve asks and where it cuts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SieveConfig {
    /// A card passes at this probability of yes or more.
    pub pass_at: f64,
    /// `instructions` or `input`: where the card text goes in the request.
    pub shape: String,
}

impl Default for SieveConfig {
    fn default() -> Self {
        Self { pass_at: 0.30, shape: "instructions".into() }
    }
}

/// `memory.mode`: how the memory tool is offered to the model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryMode {
    #[default]
    Auto,
    OnRequest,
    Off,
}

impl MemoryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OnRequest => "on_request",
            Self::Off => "off",
        }
    }
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            unfiltered_max: 5,
            recall: RecallConfig::default(),
            sources: SourcesConfig::default(),
            compile: CompileConfig::default(),
            archive: ArchiveConfig::default(),
            support_check: false,
            failures: FailuresConfig::default(),
            mode: MemoryMode::Auto,
            sieve: SieveConfig::default(),
            exhaustive_max_cards: 1000,
        }
    }
}

/// `[memory.failures]`: how far back the failures view looks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FailuresConfig {
    /// Failures older than this many days are left out.
    pub days: u32,
}

impl Default for FailuresConfig {
    fn default() -> Self {
        Self { days: 30 }
    }
}

/// `[memory.compile]`: each trigger is off at `0` or `false`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompileConfig {
    /// Compile after this many idle minutes.
    pub idle_minutes: u32,
    /// Compile every this many turns.
    pub every_turns: u32,
    /// Compile when the session ends.
    pub session_end: bool,
    /// Compile before the context is compacted.
    pub before_compaction: bool,
    /// Write memory at each checkpoint (47-04b).
    pub at_checkpoint: bool,
}

impl Default for CompileConfig {
    fn default() -> Self {
        Self { idle_minutes: 10, every_turns: 0, session_end: true, before_compaction: true, at_checkpoint: true }
    }
}

/// `[memory.archive]`: raw memory files older than `after_days` move into a zip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchiveConfig {
    pub enabled: bool,
    pub after_days: u32,
    /// Globs; empty means the library's handoff and transcript export folders.
    pub roots: Vec<String>,
    /// Also export and delete raw database rows older than `after_days`.
    pub db_rows: bool,
    /// Zip folder; empty means `<library>/archive/`.
    pub out: String,
    /// Compiled files folder; empty means `<out>/compiled/`.
    pub compiled: String,
    /// Allow deleting files git tracks clean in HEAD.
    pub tracked: bool,
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            after_days: 30,
            roots: Vec::new(),
            db_rows: false,
            out: String::new(),
            compiled: String::new(),
            tracked: false,
        }
    }
}

/// `[memory.sources]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourcesConfig {
    /// Globs under the project root indexed as `md:` rows.
    pub markdown: Vec<String>,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self { markdown: vec!["TEFF.md".into(), "docs/**/*.md".into()] }
    }
}

/// `[memory.recall]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecallConfig {
    pub weights: RecallWeights,
    /// A hit counts only when its bm25 score is at least this (47-02a).
    pub floor: f64,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self { weights: RecallWeights::default(), floor: 1.0 }
    }
}

/// `[memory.recall.weights]`: bm25 column weights of `recall_fts`, in column order.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecallWeights {
    pub line: f64,
    pub body: f64,
    pub keys_path: f64,
    pub keys_symbol: f64,
    pub keys_tag: f64,
    pub keys_meta: f64,
}

impl Default for RecallWeights {
    fn default() -> Self {
        Self { line: 1.0, body: 0.5, keys_path: 2.0, keys_symbol: 2.0, keys_tag: 1.5, keys_meta: 1.0 }
    }
}

/// `yolo` is never read from a file (plan section 27).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionMode {
    #[default]
    Manual,
    Auto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Permissions {
    pub mode: PermissionMode,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
    pub allow: Vec<String>,
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            mode: PermissionMode::Manual,
            deny: strings(&["shell(rm -rf *)", "shell(git push --force*)"]),
            ask: strings(&["shell(*)", "write(*)", "edit(*)"]),
            allow: strings(&[
                "read(*)",
                "search(*)",
                "shell(git status)",
                "shell(git diff*)",
            ]),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    pub difficulty: Difficulty,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Difficulty {
    pub files: f64,
    pub lines: f64,
    pub importers: f64,
    pub new_dependency: f64,
    pub risk_path: f64,
    pub prior_failure: f64,
    pub risk_patterns: Vec<String>,
}

impl Default for Difficulty {
    fn default() -> Self {
        Self {
            files: 0.25,
            lines: 0.20,
            importers: 0.20,
            new_dependency: 0.15,
            risk_path: 0.10,
            prior_failure: 0.10,
            risk_patterns: strings(&[
                "**/auth/**",
                "**/crypto/**",
                "**/migrations/**",
                "**/*.env*",
            ]),
        }
    }
}

/// The `[mcp]` table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServers {
    pub servers: BTreeMap<String, McpServer>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolDecision {
    Allow,
    #[default]
    Ask,
    Deny,
}

/// `[mcp.servers.<name>]`. Off until enabled (plan section 15).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServer {
    pub enabled: bool,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub default: ToolDecision,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
    /// Trust the server's read-only and destructive tool hints; off means every tool is treated as mutating.
    pub trust_hints: bool,
}

/// Hook events of plan section 13.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    SessionStart,
    UserPrompt,
    PreTool,
    PostTool,
    GateResult,
    SubagentStart,
    SubagentStop,
    PreGit,
    PreCompact,
    TurnEnd,
    SessionEnd,
    Checkpoint,
    MemoryWrite,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::UserPrompt => "user_prompt",
            Self::PreTool => "pre_tool",
            Self::PostTool => "post_tool",
            Self::GateResult => "gate_result",
            Self::SubagentStart => "subagent_start",
            Self::SubagentStop => "subagent_stop",
            Self::PreGit => "pre_git",
            Self::PreCompact => "pre_compact",
            Self::TurnEnd => "turn_end",
            Self::SessionEnd => "session_end",
            Self::Checkpoint => "checkpoint",
            Self::MemoryWrite => "memory_write",
        }
    }
}

/// `[[hooks]]` in `config.toml`, also the element of the workflow `hooks` array.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hook {
    pub event: HookEvent,
    #[serde(default, rename = "match")]
    pub matcher: Option<String>,
    #[serde(default)]
    pub run: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout_ms: u64,
    /// On `pre_tool` and `pre_git`, a timeout, crash, bad exit or bad JSON denies instead of allowing.
    #[serde(default)]
    pub fail_closed: bool,
    /// An agent to start instead of a command; boundary events only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Hook {
    /// Why the hook is invalid at load, if it is.
    // [SOT:hooks:agent] The load rules of an agent hook.
    pub fn problem(&self) -> Option<String> {
        let has_run = !self.run.trim().is_empty();
        if has_run == self.agent.is_some() {
            return Some("needs exactly one of run or agent".to_string());
        }
        if self.agent.is_some() {
            if !Self::BOUNDARY.contains(&self.event) {
                return Some(format!(
                    "an agent hook is allowed only on turn_end, checkpoint, pre_compact, session_end, subagent_stop; never on {}",
                    self.event.as_str()
                ));
            }
            if self.fail_closed {
                return Some("an agent hook never blocks; fail_closed does not apply".to_string());
            }
        }
        None
    }

    const BOUNDARY: [HookEvent; 5] =
        [HookEvent::TurnEnd, HookEvent::Checkpoint, HookEvent::PreCompact, HookEvent::SessionEnd, HookEvent::SubagentStop];
}

fn default_hook_timeout() -> u64 {
    5000
}

/// Parses one `config.toml`: syntax and types with line and column, `yolo` replaced by
/// `manual`, literal keys under `providers` refused, unknown keys stripped and listed.
pub(crate) fn parse(path: &Path, text: &str) -> Result<Parsed> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        let at = e.span().map_or(0, |s| s.start);
        parse_error(path, text, at, e.message())
    })?;
    if removed::ENFORCED {
        removed::check(path, text, removed::ENFORCED)?;
    }
    renamed::check(path, text)?;
    let yolo = doc
        .get("permissions")
        .and_then(|p| p.get("mode"))
        .and_then(|m| m.as_str())
        == Some("yolo");
    if yolo {
        doc["permissions"]["mode"] = toml_edit::value("manual");
    }
    let text = doc.to_string();
    let typed: Config = toml::from_str(&text).map_err(|e: toml::de::Error| {
        let at = e.span().map_or(0, |s| s.start);
        parse_error(path, &text, at, e.message())
    })?;
    let table: toml::Table = toml::from_str(&text).map_err(|e: toml::de::Error| {
        let at = e.span().map_or(0, |s| s.start);
        parse_error(path, &text, at, e.message())
    })?;
    let mut value = serde_json::to_value(table).map_err(|e| ConfigError::Invalid {
        path: normalise_path(path),
        message: e.to_string(),
    })?;
    if let Some(key) = literal_secret(&value) {
        return Err(ConfigError::Invalid {
            path: normalise_path(path),
            message: format!(
                "{key} holds a literal key; keys are never written to config.toml, use key_env \
                 or the keychain"
            ),
        });
    }
    let refused = super::rules::prune(&mut value, "");
    let typed: Config = if refused.is_empty() {
        typed
    } else {
        serde_json::from_value(value.clone()).map_err(|e| ConfigError::Invalid {
            path: normalise_path(path),
            message: e.to_string(),
        })?
    };
    let unknown = strip_unknown(&mut value, &to_json(&typed));
    let single_rate_models = single_rate_models(&value);
    Ok(Parsed {
        value,
        unknown,
        yolo,
        single_rate_models,
        refused,
        deprecated: Vec::new(),
    })
}

/// The dotted path of the first secret-named key holding a string under `providers`.
fn literal_secret(root: &Value) -> Option<String> {
    fn walk(v: &Value, path: &str) -> Option<String> {
        let Value::Object(m) = v else { return None };
        for (k, v) in m {
            let p = format!("{path}.{k}");
            if SECRET_KEYS.contains(&k.as_str()) && v.is_string() {
                return Some(p);
            }
            if let Some(found) = walk(v, &p) {
                return Some(found);
            }
        }
        None
    }
    walk(root.get("providers")?, "providers")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A model override that sets only one of `price_input` / `price_output`.
fn single_rate_models(value: &Value) -> Vec<(String, &'static str)> {
    let Some(providers) = value.get("providers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (p_id, p) in providers {
        let Some(models) = p.get("models").and_then(Value::as_object) else {
            continue;
        };
        for (m_id, m) in models {
            let Some(obj) = m.as_object() else { continue };
            let has_in = obj.contains_key("price_input");
            let has_out = obj.contains_key("price_output");
            if has_in ^ has_out {
                let rate = if has_in {
                    "price_input"
                } else {
                    "price_output"
                };
                out.push((format!("providers.{p_id}.models.{m_id}"), rate));
            }
        }
    }
    out
}

/// File keys stay as the spec (`price_input`, `context_window`); stored type is
/// [`teff_provider::ProviderSettings`].
mod providers_serde {
    use std::collections::BTreeMap;

    use serde::de::Deserializer;
    use serde::ser::{SerializeMap, Serializer};
    use serde::{Deserialize, Serialize};
    use teff_provider::catalogue::Price;
    use teff_provider::{ModelSettings, ProviderSettings, WireFormat};

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct ProviderWire {
        decisions_path: Option<String>,
        base_url: Option<String>,
        format: Option<WireFormat>,
        key_env: Option<String>,
        window: Option<String>,
        /// Requests per minute; absent or zero disables request pacing.
        rpm: Option<u32>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        key_failover: bool,
        headers: BTreeMap<String, String>,
        models: BTreeMap<String, ModelWire>,
    }

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct ModelWire {
        image_input: Option<bool>,
        price_input: Option<f64>,
        price_output: Option<f64>,
        price_cache_read: Option<f64>,
        price_cache_write: Option<f64>,
        context_window: Option<u64>,
    }

    impl From<ProviderWire> for ProviderSettings {
        fn from(w: ProviderWire) -> Self {
            Self {
                decisions_path: w.decisions_path,
                base_url: w.base_url,
                format: w.format,
                key_env: w.key_env,
                headers: w.headers,
                window: w.window,
                rpm: w.rpm,
                key_failover: w.key_failover,
                models: w
                    .models
                    .into_iter()
                    .map(|(k, m)| (k, ModelSettings::from(m)))
                    .collect(),
            }
        }
    }

    impl From<&ProviderSettings> for ProviderWire {
        fn from(p: &ProviderSettings) -> Self {
            Self {
                decisions_path: p.decisions_path.clone(),
                base_url: p.base_url.clone(),
                format: p.format,
                key_env: p.key_env.clone(),
                window: p.window.clone(),
                rpm: p.rpm,
                key_failover: p.key_failover,
                headers: p.headers.clone(),
                models: p
                    .models
                    .iter()
                    .map(|(k, m)| (k.clone(), ModelWire::from(m)))
                    .collect(),
            }
        }
    }

    impl From<ModelWire> for ModelSettings {
        fn from(w: ModelWire) -> Self {
            Self {
                price: w.price_input.zip(w.price_output).map(|(input, output)| Price {
                    input,
                    output,
                    cache_read: w.price_cache_read,
                    cache_write: w.price_cache_write,
                }),
                context: w.context_window,
                image_input: w.image_input,
            }
        }
    }

    impl From<&ModelSettings> for ModelWire {
        fn from(m: &ModelSettings) -> Self {
            Self {
                price_input: m.price.map(|p| p.input),
                price_output: m.price.map(|p| p.output),
                price_cache_read: m.price.and_then(|p| p.cache_read),
                price_cache_write: m.price.and_then(|p| p.cache_write),
                context_window: m.context,
                image_input: m.image_input,
            }
        }
    }

    pub fn serialize<S>(
        map: &BTreeMap<String, ProviderSettings>,
        ser: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut out = ser.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            out.serialize_entry(k, &ProviderWire::from(v))?;
        }
        out.end()
    }

    pub fn deserialize<'de, D>(de: D) -> Result<BTreeMap<String, ProviderSettings>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(BTreeMap::<String, ProviderWire>::deserialize(de)?
            .into_iter()
            .map(|(k, w)| (k, ProviderSettings::from(w)))
            .collect())
    }
}
