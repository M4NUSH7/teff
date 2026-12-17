//! The tool contract: what a tool is, what the engine hands it, and what it returns.
//! The tools themselves live in `02-loop-tools/02-tools-exec`.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::sync::watch;

use crate::config;
use crate::protocol::{AgentId, CallId, Role, SessionId, ToolStatus};

/// Why `Tool::actions` will not describe a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionError {
    /// A guard refuses the call (a protected path, outside the write lease): `Denied`, with
    /// `reason` shown as is.
    Refused { reason: String },
    /// The arguments are wrong: a `Failed` result, no `Denied` event.
    Invalid(String),
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused { reason } => write!(f, "refused: {reason}"),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl From<String> for ActionError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl From<&str> for ActionError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.to_string())
    }
}

impl From<ActionError> for String {
    fn from(e: ActionError) -> Self {
        e.to_string()
    }
}

#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub schema: Value,
    pub read_only: bool,
}

pub trait Tool: Send + Sync {
    fn def(&self) -> &ToolDef;
    // [SOT:plan:repeat-limit] Override the default repeat-failure limit for this tool.
    fn repeat_limit(&self) -> Option<u32> {
        None
    }
    /// Short display target for the status line: a path, a command, a query. At most 80
    /// characters.
    fn target(&self, input: &Value) -> String;
    /// What the call will do, for the permission check. Invalid input
    /// ([`ActionError::Invalid`]) is a failed result the model sees; a guard refusal
    /// ([`ActionError::Refused`]) is a denial. No permission check runs for either.
    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError>;
    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput>;
}

/// Builds an agent's tools. Called once per agent (the session's and each subagent's).
pub trait ToolProvider: Send + Sync {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>>;
}

#[derive(Clone, Debug)]
pub struct AgentInfo {
    pub role: Role,
    /// 0 for the session's own agent, 1 for a subagent.
    pub depth: u8,
    /// False: a read-only brief.
    pub writes: bool,
    /// MCP servers the agent may see.
    pub mcp: Vec<String>,
    /// The skills the agent may load: `None` is every enabled skill, an empty list is none.
    pub skills: Option<Vec<String>>,
}

#[derive(Clone)]
pub struct ToolCx {
    pub session: SessionId,
    pub turn: u32,
    pub call: CallId,
    pub role: Role,
    pub agent: Option<AgentId>,
    /// Project root (canonical).
    pub root: PathBuf,
    /// `library/<name>-<id>/`; `blobs/` lives here.
    pub folder: PathBuf,
    pub db: Arc<teff_store::Db>,
    pub settings: Arc<config::Settings>,
    pub index: Option<Arc<crate::index::CodeIndex>>,
    pub write_set: Option<Arc<WriteSet>>,
    /// True once the turn is interrupted.
    pub cancel: watch::Receiver<bool>,
    /// The session's live harness toggles.
    pub harness: config::HarnessCell,
    /// The agent entry's access; `None` when no entry applies.
    pub access: Option<Arc<crate::agents::Access>>,
    /// The session's shell jobs; `None` where no registry is wired.
    pub jobs: Option<Arc<crate::jobs::Jobs>>,
}

impl ToolCx {
    /// The harness toggles at this call.
    pub fn harness(&self) -> config::Harness {
        self.harness.get()
    }

    /// Stores `bytes` under the project folder's `blobs/`; returns the SHA-256 hex.
    pub fn put_blob(&self, bytes: &[u8]) -> teff_store::Result<String> {
        teff_store::blobs::put(&self.db, &self.folder, bytes)
    }

    /// The worktree this agent's unit works in (`git.isolation = "worktree"`), when one is bound to its write set.
    pub fn unit_root(&self) -> Option<PathBuf> {
        let set = self.write_set.as_ref()?;
        unit_root_for(&self.session, &set.entries)
    }

    /// The unit worktree this agent only reads (a reviewer, 22/06); never a write root.
    pub fn read_root(&self) -> Option<PathBuf> {
        read_root_for(&self.session)
    }

    /// The root the agent works under: its unit's worktree (written or read), else the project root.
    pub fn work_root(&self) -> PathBuf {
        self.unit_root().or_else(|| self.read_root()).unwrap_or_else(|| self.root.clone())
    }

    /// This context with `root` set to the unit's worktree when one is bound.
    pub fn rooted(mut self) -> Self {
        if let Some(root) = self.unit_root().or_else(|| self.read_root()) {
            self.root = root;
        }
        self
    }

    /// Relative paths are joined to the root, absolute ones kept. Not canonicalised.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = Path::new(path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.work_root().join(p)
        }
    }

    /// The project-relative path with `/` separators, or `None` when `path` lies outside the
    /// root. `..` and `.` are folded lexically.
    pub fn rel(&self, path: &Path) -> Option<String> {
        let work = self.work_root();
        let abs = lexical(&if path.is_absolute() {
            path.to_path_buf()
        } else {
            work.join(path)
        });
        let root = lexical(&work);
        let mut abs_parts = abs.components();
        for r in root.components() {
            let a = abs_parts.next()?;
            if !same_component(&a, &r) {
                return None;
            }
        }
        let rest: Vec<String> = abs_parts
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if rest.iter().any(|c| c == "..") {
            return None;
        }
        Some(if rest.is_empty() {
            ".".to_string()
        } else {
            rest.join("/")
        })
    }
}

struct UnitBinding {
    id: u64,
    session: SessionId,
    lease: WriteSet,
    root: PathBuf,
    /// A read-only binding: no write set, never a write root.
    read_only: bool,
}

static UNIT_ROOTS: Mutex<Vec<UnitBinding>> = Mutex::new(Vec::new());
static NEXT_UNIT: AtomicU64 = AtomicU64::new(1);

/// Ends the binding of a unit's worktree when dropped.
#[derive(Debug)]
pub struct UnitRoot(u64);

impl Drop for UnitRoot {
    fn drop(&mut self) {
        UNIT_ROOTS.lock().unwrap_or_else(|p| p.into_inner()).retain(|b| b.id != self.0);
    }
}

// Binds a unit's write set to its worktree; every agent of the session whose write set lies inside it works there (D10)
pub fn bind_unit_root(session: &SessionId, write_set: &[String], root: PathBuf) -> UnitRoot {
    let id = NEXT_UNIT.fetch_add(1, Ordering::Relaxed);
    let binding = UnitBinding { id, session: session.clone(), lease: WriteSet { entries: write_set.to_vec() }, root, read_only: false };
    UNIT_ROOTS.lock().unwrap_or_else(|p| p.into_inner()).push(binding);
    UnitRoot(id)
}

// Binds a unit's worktree to `session` for reading only: relative reads and read globs see the unit's changes, no write goes there (22/06)
pub fn bind_read_root(session: &SessionId, root: PathBuf) -> UnitRoot {
    let id = NEXT_UNIT.fetch_add(1, Ordering::Relaxed);
    let binding = UnitBinding { id, session: session.clone(), lease: WriteSet { entries: Vec::new() }, root, read_only: true };
    UNIT_ROOTS.lock().unwrap_or_else(|p| p.into_inner()).push(binding);
    UnitRoot(id)
}

/// The worktree bound to `session` for reading only.
pub fn read_root_for(session: &SessionId) -> Option<PathBuf> {
    let bound = UNIT_ROOTS.lock().unwrap_or_else(|p| p.into_inner());
    bound.iter().find(|b| b.read_only && b.session == *session).map(|b| b.root.clone())
}

// Binds the worktree of `parent`'s unit for `entries` to `child` too: a subagent runs under its own session (D10)
pub fn bind_unit_root_for_child(parent: &SessionId, child: &SessionId, entries: &[String]) -> Option<UnitRoot> {
    let root = unit_root_for(parent, entries)?;
    Some(bind_unit_root(child, entries, root))
}

/// The worktree bound to a unit whose write set holds every entry of `entries`; `None` for an empty list.
pub fn unit_root_for(session: &SessionId, entries: &[String]) -> Option<PathBuf> {
    if entries.is_empty() {
        return None;
    }
    let bound = UNIT_ROOTS.lock().unwrap_or_else(|p| p.into_inner());
    bound.iter().find(|b| !b.read_only && b.session == *session && entries.iter().all(|e| b.lease.allows(e))).map(|b| b.root.clone())
}

fn same_component(a: &Component<'_>, b: &Component<'_>) -> bool {
    let (a, b) = (a.as_os_str().to_string_lossy(), b.as_os_str().to_string_lossy());
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Project-relative files, or folders ending in `/`, a read-only-brief agent may write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteSet {
    pub entries: Vec<String>,
}

impl WriteSet {
    pub fn allows(&self, rel: &str) -> bool {
        let rel = rel.replace('\\', "/");
        let rel = rel.trim_start_matches("./");
        self.entries.iter().any(|e| {
            let e = e.replace('\\', "/");
            let e = e.trim_start_matches("./");
            if e.ends_with('/') {
                rel.starts_with(e)
            } else {
                rel == e
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Read,
    Search,
    /// Create or modify.
    Write,
    Delete,
    Shell,
    Mcp,
    /// `repo(<op>)`: a repo host call; the op is in `Action.tool` (22/04).
    Repo,
    /// `ci(<op>)`: a CI system call; the op is in `Action.tool` (22/05).
    Ci,
    Other,
    /// The harness's own channel: policy always allows it and no user rule matches it.
    Internal,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub kind: ActionKind,
    /// Absolute, as the tool will touch them (not canonicalised).
    pub paths: Vec<PathBuf>,
    /// Shell: the exact command line that will run.
    pub command: Option<String>,
    /// Shell: the model's command before any rewrite.
    pub source_command: Option<String>,
    /// Mcp.
    pub server: Option<String>,
    pub tool: Option<String>,
    /// The tool itself requires a prompt, with this reason.
    pub ask: Option<String>,
    /// One line for `ApprovalRequested.action`.
    pub display: String,
}

impl Action {
    pub fn new(kind: ActionKind, display: impl Into<String>) -> Self {
        Action {
            kind,
            paths: Vec::new(),
            command: None,
            source_command: None,
            server: None,
            tool: None,
            ask: None,
            display: display.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolOutput {
    pub status: ToolStatus,
    /// Exactly what the model sees.
    pub content: String,
    /// At most 80 characters; `ToolFinished.summary`.
    pub summary: Option<String>,
    pub exit_code: Option<i32>,
    /// First error line, at most 200 characters.
    pub error: Option<String>,
    pub touched: Vec<Touched>,
    /// Each becomes an `Event::Diff`.
    pub diffs: Vec<FileDiff>,
    /// Emitted after diffs and before `ToolFinished`.
    pub events: Vec<crate::protocol::Event>,
    pub compression: Option<Compression>,
    /// The run ends after the model's next response.
    pub end_run: bool,
    /// The time limit in milliseconds, when the command was stopped by it.
    pub over_time: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touched {
    /// Project-relative.
    pub path: String,
    pub change: Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Created,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub old: String,
    pub new: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Truncated,
    Rewritten,
    Outline,
    Collapsed,
    Pointer,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Truncated => "truncated",
            Method::Rewritten => "rewritten",
            Method::Outline => "outline",
            Method::Collapsed => "collapsed",
            Method::Pointer => "pointer",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compression {
    pub method: Method,
    pub bytes_before: u64,
    pub bytes_after: u64,
    /// SHA-256 of the full original under `blobs/`.
    pub blob: Option<String>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        ToolOutput {
            status: ToolStatus::Ok,
            content: content.into(),
            summary: None,
            exit_code: None,
            error: None,
            touched: Vec::new(),
            diffs: Vec::new(),
            events: Vec::new(),
            compression: None,
            end_run: false,
            over_time: None,
        }
    }

    /// A failed result whose text is the error message.
    pub fn failed(error: impl Into<String>) -> Self {
        let error = error.into();
        ToolOutput {
            status: ToolStatus::Failed,
            error: Some(error_line(&error)),
            content: error,
            ..ToolOutput::ok("")
        }
    }

    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into().chars().take(80).collect());
        self
    }

    pub fn with_end_run(mut self) -> Self {
        self.end_run = true;
        self
    }
}

/// The first line of `text`, cut at 200 characters.
pub fn error_line(text: &str) -> String {
    text.lines().next().unwrap_or("").chars().take(200).collect()
}

/// The half-size rule every compression obeys: keep the replacement only when it is at most
/// half the original.
pub fn half_size_ok(original_bytes: usize, replacement_bytes: usize) -> bool {
    replacement_bytes.saturating_mul(2) <= original_bytes
}
