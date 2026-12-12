//! `workflow.json` (plan section 6, ADR 0001): typed keys, role fallbacks, per-file parsing.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::agents::AgentsCfg;
use super::checks::Checks;
use super::config::{CacheSettings, OutputStyle, Subagents};
use super::layers::Span;
use super::merge::{Directives, Parsed, normalise_path, parse_error, strip_unknown};
use super::schema::Registry;
use super::{ConfigError, Result, to_json};

/// Arrays that concatenate global then project instead of replacing.
pub(crate) const CONCAT: [&str; 1] = ["stage"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    /// Must be 1.
    pub version: u32,
    pub roles: Roles,
    pub effort: Effort,
    pub output: super::OutputCfg,
    pub routing: WorkflowRouting,
    pub gate: Gate,
    /// The effective cap after `load`: config.toml, then global, then local workflow.
    pub subagents: Subagents,
    pub review: Review,
    pub checks: Checks,
    pub git: Git,
    pub agents: AgentsCfg,
    pub output_style: OutputStyle,
    pub budget: Budget,
    /// Role name to the MCP server names it may see.
    pub mcp: BTreeMap<String, Vec<String>>,
    /// Agent type to its prompt-caching keys; an unknown agent type is a load warning.
    pub cache: BTreeMap<String, CacheSettings>,
    /// `[deviation]`: the deviation policy (ADR 0031).
    pub deviation: crate::contract::DeviationPolicy,
    /// `[agents.<name>]` tables minus the role model lists and MCP lists; parsed by `agents::resolve`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_defs: BTreeMap<String, Value>,
    /// `[waves]`: the wave engine (22/01, 22/02).
    pub waves: WavesCfg,
    /// `[repo]`: the repo client (22/04).
    pub repo: RepoCfg,
    /// `[ci]`: the CI provider (22/05).
    pub ci: CiCfg,
    /// `[kernel]`: the run kernel (phase 42).
    pub kernel: super::KernelCfg,
    /// `[[stage]]`: extra stages after a built-in point, base layer first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage: Vec<StageCfg>,
}

impl Default for Workflow {
    fn default() -> Self {
        Self {
            version: 1,
            roles: Roles::default(),
            effort: Effort::default(),
            output: super::OutputCfg::default(),
            routing: WorkflowRouting::default(),
            gate: Gate::default(),
            subagents: Subagents::default(),
            review: Review::default(),
            checks: Checks::default(),
            git: Git::default(),
            agents: AgentsCfg::default(),
            output_style: OutputStyle::Efficient,
            budget: Budget::default(),
            mcp: BTreeMap::new(),
            cache: BTreeMap::new(),
            deviation: crate::contract::DeviationPolicy::default(),
            agent_defs: BTreeMap::new(),
            waves: WavesCfg::default(),
            repo: RepoCfg::default(),
            ci: CiCfg::default(),
            kernel: super::KernelCfg::default(),
            stage: Vec::new(),
        }
    }
}

/// One `[[stage]]` entry as written; `workflow::stages::declared` checks it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StageCfg {
    pub id: String,
    /// `plan`, `work`, `check` or `verify`.
    pub after: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Empty means all three sizes.
    pub sizes: Vec<String>,
    /// `block` or `advise`.
    pub gate: String,
    pub max_rounds: u32,
    /// Written `timeout = "10m"` in the file.
    #[serde(rename = "timeout", serialize_with = "ms_text", deserialize_with = "ms_value")]
    pub timeout_ms: u64,
}

fn ms_text<S: Serializer>(ms: &u64, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.collect_str(&format_args!("{ms}ms"))
}

fn ms_value<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<u64, D::Error> {
    let text = String::deserialize(d)?;
    super::rules::duration_ms(&text).ok_or_else(|| serde::de::Error::custom(format!("`{text}` is not a duration such as 10m")))
}

impl Default for StageCfg {
    fn default() -> Self {
        Self {
            id: String::new(),
            after: String::new(),
            run: None,
            agent: None,
            sizes: Vec::new(),
            gate: "block".into(),
            max_rounds: 3,
            timeout_ms: 600_000,
        }
    }
}

// [SOT:wf:waves-cfg] `[waves]` keys; built-in values keep v0.1 behaviour (the standard preset turns waves on).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WavesCfg {
    pub enabled: bool,
    pub min_tasks: u32,
    pub min_units: u32,
    pub max_units: u32,
    /// `off`, `warn` or `block`: the wave size rules.
    pub enforce: String,
    /// Templates run once per wave; empty entries are skipped.
    pub gate: Vec<String>,
    /// `affected`, `full` or `off`.
    pub tests: String,
    /// `write` or `off`.
    pub specs: String,
    pub specs_dir: String,
    pub adr_dir: String,
}

impl Default for WavesCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            min_tasks: 4,
            min_units: 3,
            max_units: 8,
            enforce: "warn".into(),
            gate: vec!["${cfg.checks.typecheck}".into(), "${cfg.checks.lint}".into()],
            tests: "affected".into(),
            specs: "off".into(),
            specs_dir: ".bld".into(),
            adr_dir: "docs/decisions".into(),
        }
    }
}

// [SOT:repo:cfg] `[repo]` keys (22/04).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoCfg {
    /// `auto`, `github`, `gitlab`, `bitbucket`, `command` or `none`.
    pub provider: String,
    pub slug: String,
    pub api_url: String,
    pub token_env: String,
    pub pr_title: String,
    pub pr_body: String,
    pub pr_draft: bool,
    pub command: RepoCommandCfg,
}

impl Default for RepoCfg {
    fn default() -> Self {
        Self {
            provider: "auto".into(),
            slug: String::new(),
            api_url: String::new(),
            token_env: String::new(),
            pr_title: "chore(wave): ${plan.id} ${wave.id}".into(),
            pr_body: String::new(),
            pr_draft: false,
            command: RepoCommandCfg::default(),
        }
    }
}

/// `[repo.command]`: templates for the `command` provider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoCommandCfg {
    pub open_pr: String,
    pub pr_status: String,
}

// [SOT:ci:cfg] `[ci]` keys (22/05); built-in `when = "off"` keeps v0.1 behaviour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiCfg {
    /// `auto`, `github-actions`, `gitlab-ci`, `bitbucket-pipelines`, `jenkins`, `command` or `none`.
    pub provider: String,
    /// `per_wave`, `per_plan` or `off`.
    pub when: String,
    /// `push` or `dispatch`.
    pub trigger: String,
    pub workflow: String,
    /// Duration text, `1m` to `24h`.
    pub timeout: String,
    /// Duration text, at least `10s`.
    pub poll: String,
    /// `warn` or `block`.
    pub enforce: String,
    pub token_env: String,
    pub jenkins: CiJenkinsCfg,
    pub command: CiCommandCfg,
}

impl Default for CiCfg {
    fn default() -> Self {
        Self {
            provider: "auto".into(),
            when: "off".into(),
            trigger: "push".into(),
            workflow: String::new(),
            timeout: "60m".into(),
            poll: "30s".into(),
            enforce: "warn".into(),
            token_env: String::new(),
            jenkins: CiJenkinsCfg::default(),
            command: CiCommandCfg::default(),
        }
    }
}

/// `[ci.jenkins]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiJenkinsCfg {
    pub url: String,
    pub job: String,
    pub user_env: String,
    pub token_env: String,
}

impl Default for CiJenkinsCfg {
    fn default() -> Self {
        Self {
            url: String::new(),
            job: String::new(),
            user_env: "JENKINS_USER".into(),
            token_env: "JENKINS_TOKEN".into(),
        }
    }
}

/// `[ci.command]`: templates for the `command` provider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiCommandCfg {
    pub run: String,
    pub trigger: String,
    pub status: String,
}

/// Model lists per role. Empty by default: teff ships no model names (ADR 0001).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Roles {
    pub orchestrator: Vec<ModelRef>,
    pub implementor: Vec<ModelRef>,
    pub worker: Vec<ModelRef>,
    pub reviewer: Vec<ModelRef>,
    pub utility: Vec<ModelRef>,
    /// Remote decisions providers for the typed judge; never falls back to `default`.
    pub judge: Vec<ModelRef>,
    /// Every role without a list of its own (and without a fallback role's list) uses this.
    pub default: Vec<ModelRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effort {
    pub orchestrator: String,
    pub implementor: String,
    pub worker: String,
    pub reviewer: String,
    pub utility: String,
}

impl Default for Effort {
    fn default() -> Self {
        Self {
            orchestrator: "high".into(),
            implementor: "medium".into(),
            worker: "low".into(),
            reviewer: "high".into(),
            utility: "low".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowRouting {
    pub worker_min_confidence: f64,
    pub worker_max_difficulty: f64,
}

impl Default for WorkflowRouting {
    fn default() -> Self {
        Self {
            worker_min_confidence: 0.85,
            worker_max_difficulty: 0.5,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    pub pass: f64,
    pub fill: f64,
    pub max_fill_rounds: u32,
    pub max_replans: u32,
    pub on_missing_plan: String,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            pass: 0.85,
            fill: 0.75,
            max_fill_rounds: 2,
            max_replans: 2,
            on_missing_plan: "direct".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    pub when: String,
    pub independent_model: bool,
    /// `off`, `warn` or `block`: files the diff shows changed without a recorded edit.
    pub diff_check: String,
    /// Globs of files the diff check leaves out.
    pub diff_ignore: Vec<String>,
}

/// The default `review.diff_ignore`: lockfiles and build output.
pub const DIFF_IGNORE: [&str; 5] = ["**/*.lock", "**/package-lock.json", "**/pnpm-lock.yaml", "**/go.sum", "**/target/**"];

impl Default for Review {
    fn default() -> Self {
        Self {
            when: "per_task".into(),
            independent_model: true,
            diff_check: "warn".into(),
            diff_ignore: DIFF_IGNORE.iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Git {
    pub enabled: bool,
    pub base: String,
    /// Branch kind to name pattern, `{slug}` filled in.
    pub branch: BTreeMap<String, String>,
    pub on_base: Vec<String>,
    pub commit: String,
    pub push: String,
    pub protect: Vec<String>,
    pub dirty_tree: String,
    pub push_kinds: PushKinds,
    pub kinds: BranchKinds,
    pub prune: PruneKinds,
    pub protect_default: bool,
    /// `simple` or `waves` (22/03); `waves` applies only when the plan runs in waves.
    pub mode: String,
    /// `shared` or `worktree` (22/06).
    pub isolation: String,
    pub worktree_dir: String,
    pub integ_branch: String,
    pub unit_branch: String,
    /// Empty: no wave tag.
    pub wave_tag: String,
    /// `merge-no-ff`, `squash`, `pr` or `off`.
    pub ship: String,
    /// Subset of `gate`, `review`, `ci`.
    pub ship_requires: Vec<String>,
    pub sign_commits: bool,
}

impl Default for Git {
    fn default() -> Self {
        Self {
            enabled: true,
            base: "main".into(),
            branch: [
                ("feature", "feat/{slug}"),
                ("fix", "fix/{slug}"),
                ("refactor", "refactor/{slug}"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            on_base: vec!["docs".into(), "chore".into()],
            commit: "per_task".into(),
            push: "ask".into(),
            protect: vec!["main".into()],
            dirty_tree: "ask".into(),
            push_kinds: PushKinds::default(),
            kinds: BranchKinds::default(),
            prune: PruneKinds::default(),
            protect_default: false,
            mode: "simple".into(),
            isolation: "shared".into(),
            worktree_dir: "${library}/worktrees".into(),
            integ_branch: "integ/${plan.id}-${wave.id}".into(),
            unit_branch: "u/${wave.id}/${unit.id}".into(),
            wave_tag: "wave-${plan.id}-${wave.id}".into(),
            ship: "merge-no-ff".into(),
            ship_requires: vec!["gate".into(), "review".into(), "ci".into()],
            sign_commits: false,
        }
    }
}

// [SOT:git:push-kinds] Per-kind push switches, independent of the push permission mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushKinds {
    pub unit: bool,
    pub base: bool,
    pub integ: bool,
    pub main: bool,
    pub tags: bool,
}

impl Default for PushKinds {
    fn default() -> Self {
        Self {
            unit: false,
            base: false,
            integ: false,
            main: true,
            tags: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchKinds {
    pub unit: Vec<String>,
    pub base: Vec<String>,
    pub integ: Vec<String>,
}

impl Default for BranchKinds {
    fn default() -> Self {
        Self {
            unit: ["feat/*", "fix/*", "refactor/*", "docs/*", "chore/*", "u/*"]
                .into_iter()
                .map(String::from)
                .collect(),
            base: vec!["wave/*".into()],
            integ: vec!["integ/*".into()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PruneKinds {
    pub unit: String,
    pub base: String,
    pub integ: String,
}

impl Default for PruneKinds {
    fn default() -> Self {
        Self {
            unit: "after_wave_merge".into(),
            base: "after_main_merge".into(),
            integ: "after_main_merge".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Budget {
    pub session_usd: f64,
    pub on_limit: String,
    /// `warn` or `block` for a model call with no catalogue price and no provider-reported cost.
    pub unpriced: String,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            session_usd: 5.0,
            on_limit: "pause".into(),
            unpriced: "warn".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Orchestrator,
    Implementor,
    Worker,
    Reviewer,
    Utility,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Implementor => "implementor",
            Self::Worker => "worker",
            Self::Reviewer => "reviewer",
            Self::Utility => "utility",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A role with no model after the fallbacks. `hint` is the one line shown to the user.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{hint}")]
pub struct NoModel {
    pub role: Role,
    pub hint: String,
}

impl Workflow {
    /// The judge models: the `judge` list only, since a chat model is not a judge.
    pub fn judge_models(&self) -> &[ModelRef] {
        &self.roles.judge
    }

    /// The models of a role: `orchestrator` falls back to `implementor`, then `default`;
    /// `utility` to `worker`, then `default`; every other role to `default`. Empty after that
    /// is [`NoModel`].
    pub fn models_for(&self, role: Role) -> std::result::Result<&[ModelRef], NoModel> {
        let r = &self.roles;
        let chain: &[&Vec<ModelRef>] = match role {
            Role::Orchestrator => &[&r.orchestrator, &r.implementor, &r.default],
            Role::Implementor => &[&r.implementor, &r.default],
            Role::Worker => &[&r.worker, &r.default],
            Role::Reviewer => &[&r.reviewer, &r.default],
            Role::Utility => &[&r.utility, &r.worker, &r.default],
        };
        match chain.iter().find(|l| !l.is_empty()) {
            Some(list) => Ok(list),
            None => Err(NoModel {
                role,
                hint: format!(
                    "no model is set for the {role} role and no default model; set one with /model default"
                ),
            }),
        }
    }
}

/// `provider/model`, split on the first `/`; the model may contain more (`openrouter/v/m`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl FromStr for ModelRef {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s.split_once('/') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => Ok(Self {
                provider: p.to_string(),
                model: m.to_string(),
            }),
            _ => Err(format!("`{s}` is not provider/model")),
        }
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

impl Serialize for ModelRef {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ModelRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Parses one `workflow.json`: syntax and types with line and column, `version` checked,
/// unknown keys stripped and listed.
pub(crate) fn parse(path: &Path, text: &str) -> Result<Parsed> {
    let json_error = |e: serde_json::Error| {
        let message = e.to_string();
        let suffix = format!(" at line {} column {}", e.line(), e.column());
        ConfigError::Parse {
            path: normalise_path(path),
            line: e.line(),
            column: e.column(),
            message: message.trim_end_matches(&suffix).to_string(),
        }
    };
    let value: Value = serde_json::from_str(text).map_err(json_error)?;
    if !value.is_object() {
        return Err(parse_error(path, text, 0, "expected a JSON object"));
    }
    let typed: Workflow = serde_json::from_str(text).map_err(json_error)?;
    if typed.version != 1 {
        return Err(ConfigError::Invalid {
            path: normalise_path(path),
            message: format!("version must be 1, got {}", typed.version),
        });
    }
    validate(path, value, typed)
}

/// The tail both file formats share: refused values and unknown keys come out of `value`.
fn validate(path: &Path, mut value: Value, typed: Workflow) -> Result<Parsed> {
    let refused = super::rules::prune(&mut value, "workflow");
    let typed: Workflow = if refused.is_empty() {
        typed
    } else {
        serde_json::from_value(value.clone()).map_err(|e| ConfigError::Invalid {
            path: normalise_path(path),
            message: e.to_string(),
        })?
    };
    let mut unknown = strip_unknown(&mut value, &to_json(&typed));
    let mut typed = typed;
    unknown.extend(strip_unknown_agents(&mut value, &mut typed));
    Ok(Parsed {
        value,
        unknown,
        yolo: false,
        single_rate_models: Vec::new(),
        refused,
        deprecated: Vec::new(),
    })
}

/// Keys the loader itself reads from a version 2 file; the typed [`Workflow`] never holds them.
pub(crate) const CORE_KEYS: [&str; 5] = ["version", "preset", "policy", "merge", "vars"];

fn keys_of<T: serde::Serialize + Default>() -> Vec<String> {
    to_json(&T::default())
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// The names of the model lists in `roles`.
static ROLE_NAMES: LazyLock<Vec<String>> = LazyLock::new(keys_of::<Roles>);
/// The scalar keys of `agents`: the mailbox limits.
static MAILBOX_NAMES: LazyLock<Vec<String>> = LazyLock::new(keys_of::<AgentsCfg>);

/// The v2 key of a typed workflow key: `roles.<r>` is `agents.<r>.models`, `mcp.<r>` is `agents.<r>.mcp`.
pub(crate) fn v2_key(rel: &str) -> Option<String> {
    let segs: Vec<&str> = rel.split('.').collect();
    match segs.as_slice() {
        ["roles", name] => Some(format!("agents.{name}.models")),
        ["mcp", name] if !MAILBOX_NAMES.iter().any(|m| m.as_str() == *name) => Some(format!("agents.{name}.mcp")),
        _ => None,
    }
}

/// The typed workflow key of a v2 key, the inverse of [`v2_key`].
pub(crate) fn typed_key(rel: &str) -> Option<String> {
    let segs: Vec<&str> = rel.split('.').collect();
    match segs.as_slice() {
        ["agents", name, "models"] if ROLE_NAMES.iter().any(|r| r.as_str() == *name) => Some(format!("roles.{name}")),
        ["agents", name, "mcp"] => Some(format!("mcp.{name}")),
        _ => None,
    }
}

fn agent_table<'a>(root: &'a mut serde_json::Map<String, Value>, name: &str) -> Option<&'a mut serde_json::Map<String, Value>> {
    let agents = root
        .entry("agents")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()?;
    agents
        .entry(name.to_string())
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
}

/// Rewrites a typed workflow object to v2 names; an `mcp` role named like a mailbox key stays put.
pub(crate) fn to_v2(value: &mut Value) {
    let Value::Object(root) = value else { return };
    if let Some(Value::Object(defs)) = root.shift_remove("agent_defs") {
        for (name, table) in defs {
            if let (Value::Object(fields), Some(t)) = (table, agent_table(root, &name)) {
                t.extend(fields);
            }
        }
    }
    let roles = root.shift_remove("roles");
    let mcp = root.shift_remove("mcp");
    match roles {
        Some(Value::Object(roles)) if !roles.is_empty() => {
            for (role, list) in roles {
                if let Some(t) = agent_table(root, &role) {
                    t.insert("models".into(), list);
                }
            }
        }
        Some(other) => {
            root.insert("roles".into(), other);
        }
        None => {}
    }
    match mcp {
        Some(Value::Object(mcp)) if !mcp.is_empty() => {
            let mut left = serde_json::Map::new();
            for (role, list) in mcp {
                if MAILBOX_NAMES.contains(&role) {
                    left.insert(role, list);
                } else if let Some(t) = agent_table(root, &role) {
                    t.insert("mcp".into(), list);
                }
            }
            if !left.is_empty() {
                root.insert("mcp".into(), Value::Object(left));
            }
        }
        Some(other) => {
            root.insert("mcp".into(), other);
        }
        None => {}
    }
}

/// The typed view of a v2-named workflow object: core keys out, agent lists back under `roles` and `mcp`.
pub(crate) fn to_typed(full: &Value) -> Value {
    let mut v = full.clone();
    let Value::Object(root) = &mut v else { return v };
    for key in CORE_KEYS {
        root.shift_remove(key);
    }
    let Some(Value::Object(agents)) = root.shift_remove("agents") else { return v };
    let mut scalars = serde_json::Map::new();
    let mut defs = serde_json::Map::new();
    for (name, item) in agents {
        let Value::Object(table) = item else {
            scalars.insert(name, item);
            continue;
        };
        let role = ROLE_NAMES.contains(&name);
        if !matches!(name.as_str(), "judge" | "default") {
            let mut rest = table.clone();
            rest.shift_remove("mcp");
            if role {
                rest.shift_remove("models");
            }
            if !rest.is_empty() {
                defs.insert(name.clone(), Value::Object(rest));
            }
        }
        if let Some(models) = table.get("models").filter(|_| role) {
            let roles = root
                .entry("roles")
                .or_insert_with(|| Value::Object(Default::default()));
            if let Some(r) = roles.as_object_mut() {
                r.insert(name.clone(), models.clone());
            }
        }
        if let Some(list) = table.get("mcp") {
            let mcp = root
                .entry("mcp")
                .or_insert_with(|| Value::Object(Default::default()));
            if let Some(m) = mcp.as_object_mut() {
                m.insert(name.clone(), list.clone());
            }
        }
    }
    if !scalars.is_empty() {
        root.insert("agents".into(), Value::Object(scalars));
    }
    if !defs.is_empty() {
        root.insert("agent_defs".into(), Value::Object(defs));
    }
    v
}

/// One workflow file (either format) read into v2 names, with what the layer loader needs.
pub(crate) struct LayerFile {
    /// v2-named, typed keys plus registry extras and core keys, without `[merge]`.
    pub value: Value,
    pub parsed: Parsed,
    /// Unknown keys, as the warning lines that name file, line and column.
    pub unknown_lines: Vec<String>,
    pub spans: BTreeMap<String, Span>,
    pub directives: Directives,
    /// `[policy].lock` and where it is written.
    pub lock: Vec<String>,
    pub lock_at: Span,
    pub preset: Option<(String, Span)>,
}

impl LayerFile {
    pub fn warnings(&self, path: &Path) -> Vec<String> {
        let mut out = self.unknown_lines.clone();
        out.extend(self.parsed.warnings(path));
        out
    }

    /// A version 1 file: its typed keys renamed to v2.
    pub fn from_json(parsed: Parsed) -> Self {
        let mut value = parsed.value.clone();
        to_v2(&mut value);
        Self {
            value,
            parsed,
            unknown_lines: Vec::new(),
            spans: BTreeMap::new(),
            directives: Directives::default(),
            lock: Vec::new(),
            lock_at: Span::default(),
            preset: None,
        }
    }
}

/// The position of a byte offset of `text`, 1-based.
pub(crate) fn span_at(text: &str, offset: usize) -> Span {
    let offset = offset.min(text.len());
    let before = &text[..text.floor_char_boundary(offset)];
    Span {
        line: before.matches('\n').count() as u32 + 1,
        col: before.rsplit('\n').next().map_or(0, |l| l.chars().count()) as u32 + 1,
    }
}

/// The position of every key of a TOML document, keyed by dotted path.
pub(crate) fn collect_spans(doc: &toml_edit::Document<&str>, text: &str) -> BTreeMap<String, Span> {
    fn walk(t: &dyn toml_edit::TableLike, text: &str, prefix: &str, out: &mut BTreeMap<String, Span>) {
        for (k, item) in t.iter() {
            let path = super::merge::join(prefix, k);
            if let Some(range) = t.get_key_value(k).and_then(|(key, _)| key.span()) {
                out.insert(path.clone(), span_at(text, range.start));
            }
            match item {
                toml_edit::Item::Table(inner) => walk(inner, text, &path, out),
                toml_edit::Item::Value(toml_edit::Value::InlineTable(inner)) => walk(inner, text, &path, out),
                _ => {}
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(doc.as_table(), text, "", &mut out);
    out
}

/// Parses one `workflow.toml` (version, `[merge]`, `[policy].lock`, `preset`); unknown keys carry their position.
pub(crate) fn parse_toml(path: &Path, text: &str, registry: &Registry) -> Result<LayerFile> {
    let path = normalise_path(path);
    let toml_error = |offset: Option<std::ops::Range<usize>>, message: &str| {
        parse_error(&path, text, offset.map_or(0, |r| r.start), message)
    };
    let doc = toml_edit::Document::parse(text).map_err(|e| toml_error(e.span(), e.message()))?;
    let spans = collect_spans(&doc, text);
    let table: toml::Table = toml::from_str(text).map_err(|e| toml_error(e.span(), e.message()))?;
    let mut value = serde_json::to_value(&table).map_err(|e| ConfigError::Invalid {
        path: path.clone(),
        message: e.to_string(),
    })?;
    let err_at = |key: &str, msg: String| {
        let s = spans.get(key).copied().unwrap_or(Span { line: 1, col: 1 });
        ConfigError::At { file: path.clone(), line: s.line, col: s.col, msg }
    };
    if let Some(v) = value.get("version") {
        match v.as_u64() {
            Some(1 | 2) => {}
            Some(n) => return Err(err_at("version", format!("version {n} is newer than this teff reads; update teff"))),
            None => return Err(err_at("version", "version must be 1 or 2".into())),
        }
    }
    let directives = match value.as_object_mut().and_then(|o| o.shift_remove("merge")) {
        None => Directives::default(),
        Some(Value::Object(m)) => parse_directives(&m, &err_at)?,
        Some(_) => return Err(err_at("merge", "merge must be a table".into())),
    };
    let preset = match value.get("preset") {
        None => None,
        Some(Value::String(s)) => Some((s.clone(), spans.get("preset").copied().unwrap_or_default())),
        Some(_) => return Err(err_at("preset", "preset must be a name".into())),
    };
    let lock = match value.get("policy").and_then(|p| p.get("lock")) {
        None => Vec::new(),
        Some(v) => string_list(v).ok_or_else(|| err_at("policy.lock", "policy.lock must be a list of keys".into()))?,
    };
    if let Some(Value::Object(agents)) = value.get("agents") {
        for (name, item) in agents {
            if item.is_object() && MAILBOX_NAMES.iter().any(|m| m == name) {
                return Err(err_at(
                    &format!("agents.{name}"),
                    format!("`{name}` is a setting of agents, not an agent name"),
                ));
            }
        }
    }
    // Checked before the typed read and the rule pruning, which would drop the bad value silently.
    if let Some(stages) = table.get("stage") {
        check_stages(&path, text, &doc, stages)?;
    }
    let typed_in = to_typed(&value);
    let typed: Workflow = serde_json::from_value(typed_in.clone()).map_err(|e| ConfigError::Invalid {
        path: path.clone(),
        message: e.to_string(),
    })?;
    let mut parsed = validate(&path, typed_in, typed)?;
    let drop_key = |value: &mut Value, rel: &str| {
        super::merge::remove_path(value, rel);
        if let Some(v2) = v2_key(rel) {
            super::merge::remove_path(value, &v2);
        }
    };
    for (key, _) in &parsed.refused {
        drop_key(&mut value, key.strip_prefix("workflow.").unwrap_or(key));
    }
    let mut unknown_lines = Vec::new();
    let mut unknown = Vec::new();
    for key in std::mem::take(&mut parsed.unknown) {
        if super::layers::registry_knows(registry, &format!("workflow.{key}")) {
            continue;
        }
        drop_key(&mut value, &key);
        let at = spans.get(&key).copied().unwrap_or_default();
        let mut line = format!("unknown key {key} in {}:{}:{}", path.display(), at.line, at.col);
        if key == "hooks" {
            line.push_str("; hooks in workflow.toml is now hooks in config.toml; move the entries");
        }
        unknown_lines.push(line);
        unknown.push(key);
    }
    parsed.unknown = unknown;
    to_v2(&mut value);
    let lock_at = spans.get("policy.lock").copied().unwrap_or_default();
    Ok(LayerFile {
        value,
        parsed,
        unknown_lines,
        spans,
        directives,
        lock,
        lock_at,
        preset,
    })
}

/// Refuses a `[[stage]]` entry with a bad field, at the line and column of its key.
fn check_stages(path: &Path, text: &str, doc: &toml_edit::Document<&str>, found: &toml::Value) -> Result<()> {
    let entries: Option<Vec<toml::Table>> =
        found.as_array().and_then(|items| items.iter().map(|item| item.as_table().cloned()).collect());
    let (offset, msg) = match entries {
        None => (None, "stage is written as [[stage]] tables".to_string()),
        Some(entries) => {
            let problems = crate::workflow::stages::validate_entries(&entries);
            let Some(first) = problems.first() else { return Ok(()) };
            let tables = doc.as_table().get("stage").and_then(toml_edit::Item::as_array_of_tables);
            let offset = tables.and_then(|all| all.get(first.index)).and_then(|entry| {
                entry.get_key_value(&first.key).and_then(|(key, _)| key.span()).or_else(|| entry.span())
            });
            (offset, problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))
        }
    };
    let at = offset.map_or(Span { line: 1, col: 1 }, |range| span_at(text, range.start));
    Err(ConfigError::At { file: path.to_path_buf(), line: at.line, col: at.col, msg })
}

fn string_list(v: &Value) -> Option<Vec<String>> {
    v.as_array()?.iter().map(|s| s.as_str().map(str::to_string)).collect()
}

/// The `[merge]` table: `append`, `replace` (lists of keys) and `remove` (key to values).
fn parse_directives(
    m: &serde_json::Map<String, Value>,
    err_at: &dyn Fn(&str, String) -> ConfigError,
) -> Result<Directives> {
    let key = |p: &str| {
        let p = p.strip_prefix("workflow.").unwrap_or(p);
        v2_key(p).unwrap_or_else(|| p.to_string())
    };
    let mut d = Directives::default();
    for (name, v) in m {
        let here = format!("merge.{name}");
        match name.as_str() {
            "append" | "replace" => {
                let list = string_list(v)
                    .ok_or_else(|| err_at(&here, format!("{here} must be a list of keys")))?;
                let list = list.iter().map(|p| key(p));
                if name == "append" {
                    d.append.extend(list);
                } else {
                    d.replace.extend(list);
                }
            }
            "remove" => {
                let Value::Object(t) = v else {
                    return Err(err_at(&here, "merge.remove must be a table of key = [values]".into()));
                };
                for (path, values) in t {
                    let Value::Array(values) = values else {
                        return Err(err_at(&here, format!("merge.remove.{path} must be a list")));
                    };
                    d.remove.push((key(path), values.clone()));
                }
            }
            other => {
                return Err(err_at(
                    &here,
                    format!("unknown merge directive `{other}`; known: append, remove, replace"),
                ));
            }
        }
    }
    Ok(d)
}

/// Removes `cache.<name>` entries whose name is not an agent type, from the file's value and the
/// typed workflow; returns their dotted paths.
fn strip_unknown_agents(value: &mut Value, typed: &mut Workflow) -> Vec<String> {
    const AGENTS: [&str; 5] = ["orchestrator", "implementor", "worker", "reviewer", "utility"];
    let unknown: Vec<String> = typed
        .cache
        .keys()
        .filter(|name| !AGENTS.contains(&name.as_str()))
        .cloned()
        .collect();
    for name in &unknown {
        typed.cache.remove(name);
        if let Some(Value::Object(cache)) = value.get_mut("cache") {
            cache.shift_remove(name);
        }
    }
    unknown.into_iter().map(|name| format!("cache.{name}")).collect()
}
