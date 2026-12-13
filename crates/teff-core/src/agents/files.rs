//! Agent files: one `{prefix}.{name}.toml` read into an `AgentDef` with its base and scope.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::resolve::default_returns;
use super::{AgentDef, Base, Network, ReturnShape};
use crate::commands::primaries;
use crate::config::ModelRef;
use crate::contract::DeviationOverride;

/// Where an agent file was found, lowest precedence first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentScope {
    Bundled,
    Global,
    Project,
}

/// One parsed agent file; the base comes from the file name prefix.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentFile {
    pub path: PathBuf,
    pub name: String,
    pub base: Base,
    pub scope: AgentScope,
    pub def: AgentDef,
}

/// Why one agent file did not load; `Display` names the file, the line when there is one, and the cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFileError {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for AgentFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.path.display())?;
        if let Some(line) = self.line {
            write!(f, "line {line}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for AgentFileError {}

/// The keys an agent file accepts, each with a one-line doc.
pub const AGENT_FILE_KEYS: [(&str, &str); 21] = [
    ("description", "One line that says what the agent is for"),
    ("models", "Model references tried in order, each provider/model"),
    ("effort", "Reasoning effort: low, medium or high"),
    ("skills", "Skills loaded into the agent's prompt"),
    ("tools", "Tools the agent may call, cut to the base ceiling"),
    ("read", "Path globs the agent may read, cut to the base ceiling"),
    ("write", "Path globs the agent may write, cut to the base ceiling"),
    ("exec", "Shell commands the agent may run, cut to the base ceiling"),
    ("network", "Network access: off, ask or a list of hosts"),
    ("mcp", "MCP servers the agent may use, cut to the base ceiling"),
    ("max_turns", "Most model calls one run may use"),
    ("budget_usd", "Most money one run may spend, in US dollars"),
    ("budget_tokens", "Most tokens one run may use"),
    ("deviation", "Per-agent override of the deviation policy"),
    ("prompt", "Inline prompt text; not with prompt_file"),
    ("prompt_file", "Path of a prompt file; not with prompt"),
    ("returns", "Shape of the return: ranges, verdict, record or text"),
    ("slash", "Whether the agent has a /name command"),
    ("spawnable", "Whether the lead may start the agent with the spawn tool"),
    ("may_spawn", "Agents this one may start; only a depth-0 agent spawns"),
    ("id_prefix", "One letter that starts the agent's display id"),
];

const PREFIX_LIST: &str = "orchestrator, implementor, worker, explore, reviewer, utility";

/// The keys of one agent file as written; `deny_unknown_fields` makes serde list the accepted keys.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawAgent {
    description: Option<String>,
    models: Option<Vec<ModelRef>>,
    effort: Option<String>,
    skills: Option<Vec<String>>,
    tools: Option<Vec<String>>,
    read: Option<Vec<String>>,
    write: Option<Vec<String>>,
    exec: Option<Vec<String>>,
    network: Option<Network>,
    mcp: Option<Vec<String>>,
    max_turns: Option<u32>,
    budget_usd: Option<f64>,
    budget_tokens: Option<u64>,
    deviation: Option<DeviationOverride>,
    prompt: Option<String>,
    prompt_file: Option<String>,
    returns: Option<ReturnShape>,
    slash: Option<bool>,
    spawnable: Option<bool>,
    may_spawn: Option<Vec<String>>,
    id_prefix: Option<char>,
}

fn fail(path: &Path, line: Option<usize>, message: impl Into<String>) -> AgentFileError {
    AgentFileError { path: path.to_path_buf(), line, message: message.into() }
}

/// `name` matches `[a-z][a-z0-9-]{1,31}`.
fn name_fits(name: &str) -> bool {
    let mut chars = name.chars();
    (2..=32).contains(&name.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The 1-based line of a byte offset; an error without a span says line 1.
fn line_of(text: &str, offset: Option<usize>) -> usize {
    let end = offset.unwrap_or(0).min(text.len());
    text.as_bytes()[..end].iter().filter(|b| **b == b'\n').count() + 1
}

// [SOT:agents:file] The one parser of an agent file: file name, name rules, accepted keys, defaults.
pub fn parse_file(path: &Path, text: &str, scope: AgentScope) -> Result<AgentFile, AgentFileError> {
    let bad_name = || {
        fail(path, None, format!("file name must be <prefix>.<name>.toml, prefix one of {PREFIX_LIST}"))
    };
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(bad_name)?;
    let stem = file_name.strip_suffix(".toml").ok_or_else(bad_name)?;
    let (prefix, name) = stem.split_once('.').ok_or_else(bad_name)?;
    let base = Base::parse(prefix).ok_or_else(bad_name)?;
    if name.contains('.') {
        return Err(bad_name());
    }
    if !name_fits(name) {
        return Err(fail(path, None, format!("agent name `{name}` must match [a-z][a-z0-9-]{{1,31}}")));
    }
    if let Some(built_in) = Base::parse(name) {
        if built_in != base {
            return Err(fail(
                path,
                None,
                format!("the name `{name}` is the built-in {name}; use the prefix `{name}` or pick another name"),
            ));
        }
    } else if primaries::place_of(name).is_some() || primaries::find(name).is_some() {
        return Err(fail(path, None, format!("`{name}` is a command name; rename the file")));
    }

    let raw: RawAgent = toml::from_str(text).map_err(|e| {
        let line = line_of(text, e.span().map(|s| s.start));
        fail(path, Some(line), e.message().trim_end())
    })?;
    if raw.prompt.is_some() && raw.prompt_file.is_some() {
        return Err(fail(path, None, "use either prompt or prompt_file, not both"));
    }
    let def = AgentDef {
        description: raw.description,
        models: raw.models,
        effort: raw.effort,
        prompt: raw.prompt_file,
        skills: raw.skills,
        tools: raw.tools,
        read: raw.read,
        write: raw.write,
        exec: raw.exec,
        network: raw.network,
        mcp: raw.mcp,
        max_turns: raw.max_turns,
        budget_usd: raw.budget_usd,
        budget_tokens: raw.budget_tokens,
        deviation: raw.deviation,
        may_spawn: raw.may_spawn,
        id_prefix: raw.id_prefix,
        returns: Some(raw.returns.unwrap_or_else(|| default_returns(base))),
        slash: Some(raw.slash.unwrap_or(false)),
        spawnable: Some(raw.spawnable.unwrap_or(true)),
        prompt_text: raw.prompt,
        ..AgentDef::default()
    };
    Ok(AgentFile { path: path.to_path_buf(), name: name.to_string(), base, scope, def })
}

/// Every `*.toml` file of one folder in name order; a missing folder gives nothing, a bad file is reported and the rest load.
pub fn load_dir(dir: &Path, scope: AgentScope) -> (Vec<AgentFile>, Vec<AgentFileError>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), Vec::new()),
        Err(e) => return (Vec::new(), vec![fail(dir, None, format!("cannot read the folder: {e}"))]),
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "toml") && p.is_file())
        .collect();
    paths.sort();
    let mut files = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let parsed = match std::fs::read_to_string(&path) {
            Ok(text) => parse_file(&path, &text, scope),
            Err(e) => Err(fail(&path, None, format!("cannot read the file: {e}"))),
        };
        match parsed {
            Ok(file) => files.push(file),
            Err(e) => errors.push(e),
        }
    }
    (files, errors)
}

/// One error per name defined twice, naming both paths.
pub fn check_unique(files: &[AgentFile]) -> Vec<AgentFileError> {
    let mut by_name: BTreeMap<&str, Vec<&AgentFile>> = BTreeMap::new();
    for file in files {
        by_name.entry(file.name.as_str()).or_default().push(file);
    }
    by_name
        .into_iter()
        .filter(|(_, group)| group.len() > 1)
        .map(|(name, group)| {
            let paths: Vec<String> = group.iter().map(|f| f.path.display().to_string()).collect();
            let (last, rest) = paths.split_last().expect("a group of two or more");
            let message = format!("agent name `{name}` is defined twice: {} and {last}", rest.join(", "));
            fail(&group[1].path, None, message)
        })
        .collect()
}
