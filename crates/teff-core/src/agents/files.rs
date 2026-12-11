//! Agent files: one `{prefix}.{name}.toml` read into an `AgentDef` with its base and scope.

use std::fmt;
use std::path::{Path, PathBuf};

use super::{AgentDef, Base};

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
pub const AGENT_FILE_KEYS: [(&str, &str); 19] = [
    ("description", ""),
    ("models", ""),
    ("effort", ""),
    ("skills", ""),
    ("tools", ""),
    ("read", ""),
    ("write", ""),
    ("exec", ""),
    ("network", ""),
    ("mcp", ""),
    ("max_turns", ""),
    ("budget_usd", ""),
    ("budget_tokens", ""),
    ("deviation", ""),
    ("prompt", ""),
    ("prompt_file", ""),
    ("returns", ""),
    ("slash", ""),
    ("spawnable", ""),
];

// [SOT:agents:file] The one parser of an agent file: file name, name rules, accepted keys, defaults.
pub fn parse_file(path: &Path, text: &str, scope: AgentScope) -> Result<AgentFile, AgentFileError> {
    let _ = (path, text, scope);
    unimplemented!()
}

/// Every `*.toml` file of one folder in name order; a missing folder gives nothing, a bad file is reported and the rest load.
pub fn load_dir(dir: &Path, scope: AgentScope) -> (Vec<AgentFile>, Vec<AgentFileError>) {
    let _ = (dir, scope);
    unimplemented!()
}

/// One error per name defined twice, naming both paths.
pub fn check_unique(files: &[AgentFile]) -> Vec<AgentFileError> {
    let _ = files;
    unimplemented!()
}
