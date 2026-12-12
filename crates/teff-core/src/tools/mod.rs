//! The five built-in tools (read, search, edit, write, shell) on the [`Tool`] trait, and the
//! hooks other deliverables use to change what they return (plan sections 19, 25, 27).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::Value;
use teff_store::{new_id, now_ms, rows};

use crate::protocol::Role;
use crate::session::Prepared;
use crate::tool::{Tool, ToolCx, ToolProvider, AgentInfo};

pub mod cut;
mod edit;
pub mod guard;
pub mod log;
mod read;
pub mod rtk;
mod search;
mod shell;
mod write;

pub use search::Hit;
pub(crate) use shell::shell_command;

use log::{ReadLog, SearchLog};

/// Reshapes a whole-file read at its first read (the code index installs an outline).
pub trait ReadShaper: Send + Sync {
    /// `rel` is the project-relative path. `None` leaves the full content.
    fn shape(&self, rel: &str, content: &str, cx: &ToolCx) -> Option<String>;
}

/// Takes a prefix off a search pattern (`sot:AUTH`) and narrows the files searched.
pub trait SearchFilter: Send + Sync {
    /// The remaining pattern and a predicate over project-relative paths, or `None` when the
    /// pattern is not this filter's.
    #[allow(clippy::type_complexity)]
    fn take(&self, pattern: &str) -> Option<(String, Arc<dyn Fn(&str) -> bool + Send + Sync>)>;
}

/// Replaces the rendered hits of a search (the code index collapses them to symbols).
pub trait SearchShaper: Send + Sync {
    /// `nth` is how many times this exact search has run (1 for the first).
    fn shape(&self, hits: &[Hit], nth: u32, cx: &ToolCx) -> Option<String>;
}

/// State every tool instance of a session shares.
pub(crate) struct Core {
    pub home_root: PathBuf,
    pub rtk: PathBuf,
    rtk_logged: AtomicBool,
    /// Rewritten commands waiting for their `call`, keyed by call id and original command.
    rewrites: Mutex<HashMap<String, String>>,
    pub read_shapers: RwLock<Vec<Arc<dyn ReadShaper>>>,
    pub search_shapers: RwLock<Vec<Arc<dyn SearchShaper>>>,
    pub search_filters: RwLock<Vec<Arc<dyn SearchFilter>>>,
    /// `index.nav_tools`: the `read` tool offers `symbol`; set once at install.
    pub nav_tools: AtomicBool,
}

impl Core {
    /// Logs a problem with RTK, once per session.
    pub fn log_rtk_problem(&self, cx: &ToolCx, why: &str) {
        if self.rtk_logged.swap(true, Ordering::SeqCst) {
            return;
        }
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: Some(cx.session.0.clone()),
            kind: "tool".into(),
            code: Some("rtk".into()),
            message: format!("command compression is off for this session: {why}"),
            context: None,
            created_at: now_ms(),
        };
        cx.db.submit(move |tx| rows::insert_error(tx, &row));
    }

    pub fn stash_rewrite(&self, cx: &ToolCx, original: &str, command: &str) {
        let mut map = self.rewrites.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 64 {
            map.clear();
        }
        map.insert(format!("{}\0{original}", cx.call.0), command.to_string());
    }

    pub fn take_rewrite(&self, cx: &ToolCx, original: &str) -> Option<String> {
        let mut map = self.rewrites.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(&format!("{}\0{original}", cx.call.0))
    }
}

/// Registers the five tools; later deliverables find it again through
/// `EngineBuilder::get::<BuiltinTools>()` to attach shapers and filters.
pub struct BuiltinTools {
    core: Arc<Core>,
    /// The commands a reviewer may run (`workflow.checks`).
    checks: Vec<String>,
}

impl BuiltinTools {
    pub fn new(home_root: PathBuf, rtk: PathBuf, checks: Vec<String>) -> Self {
        BuiltinTools {
            core: Arc::new(Core {
                home_root,
                rtk,
                rtk_logged: AtomicBool::new(false),
                rewrites: Mutex::new(HashMap::new()),
                read_shapers: RwLock::new(Vec::new()),
                search_shapers: RwLock::new(Vec::new()),
                search_filters: RwLock::new(Vec::new()),
                nav_tools: AtomicBool::new(false),
            }),
            checks,
        }
    }

    /// A shell whose commands are held to the agent's `exec` patterns through `ToolCx.access`.
    pub fn exec_shell(&self) -> Arc<dyn Tool> {
        Arc::new(shell::ShellTool::new(self.core.clone(), None))
    }

    /// Turns `index.nav_tools` on or off for the tools made after this call.
    pub fn set_nav_tools(&self, on: bool) {
        self.core.nav_tools.store(on, Ordering::Relaxed);
    }

    /// Whether `index.nav_tools` is on for this session.
    pub fn nav_tools(&self) -> bool {
        self.core.nav_tools.load(Ordering::Relaxed)
    }

    pub fn read_shaper(&self, s: Arc<dyn ReadShaper>) {
        self.core
            .read_shapers
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(s);
    }

    pub fn search_shaper(&self, s: Arc<dyn SearchShaper>) {
        self.core
            .search_shapers
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(s);
    }

    pub fn search_filter(&self, f: Arc<dyn SearchFilter>) {
        self.core
            .search_filters
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(f);
    }

    /// The filters registered so far, for the tools that read the same prefixes (`code find`
    /// and `code map` take `sot:` as `search` does).
    pub fn search_filters(&self) -> Vec<Arc<dyn SearchFilter>> {
        self.core
            .search_filters
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl ToolProvider for BuiltinTools {
    /// Fresh instances for every agent, so read and search logs are per agent.
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let core = &self.core;
        let mut tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(read::ReadTool::new(core.clone(), Arc::new(ReadLog::default()))),
            Arc::new(search::SearchTool::new(core.clone(), Arc::new(SearchLog::default()))),
        ];
        if agent.depth == 0 {
            tools.push(Arc::new(edit::EditTool::new(core.clone())));
            tools.push(Arc::new(write::WriteTool::new(core.clone())));
            tools.push(Arc::new(shell::ShellTool::new(core.clone(), None)));
        } else if agent.role == Role::Reviewer {
            tools.push(Arc::new(shell::ShellTool::new(
                core.clone(),
                Some(self.checks.clone()),
            )));
        } else if agent.writes {
            tools.push(Arc::new(edit::EditTool::new(core.clone())));
            tools.push(Arc::new(write::WriteTool::new(core.clone())));
        }
        tools
    }
}

/// An agent's tools cut down to its `tools` list; tools outside the five built-ins stay.
pub fn narrow(tools: Vec<Arc<dyn Tool>>, access: &crate::agents::Access) -> Vec<Arc<dyn Tool>> {
    tools.into_iter().filter(|t| access.keeps_tool(&t.def().name)).collect()
}

/// The wiring line: registers the tools, the process-sweep hook, and the typed slot.
pub fn install(b: &mut crate::engine::EngineBuilder, p: &Prepared) {
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    let checks = &p.settings.workflow.checks;
    let checks: Vec<String> = [&checks.typecheck, &checks.test, &checks.lint]
        .into_iter()
        .flatten()
        .map(|c| c.trim().to_string())
        .collect();
    let tools = Arc::new(BuiltinTools::new(
        p.home.root().to_path_buf(),
        p.home.bin().join(rtk_name),
        checks,
    ));
    tools.set_nav_tools(p.settings.config.index.nav_tools);
    b.put(tools.clone());
    b.tools(tools);
    b.hook(Arc::new(crate::exec::SweepHook));
}

// ---------------------------------------------------------------------------------------
// Argument helpers shared by the tools

pub(crate) fn str_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    match input.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(format!("`{key}` must be a string")),
        None => Err(format!("missing `{key}`")),
    }
}

pub(crate) fn opt_str<'a>(input: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

pub(crate) fn opt_u64(input: &Value, key: &str) -> Result<Option<u64>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a non-negative integer")),
    }
}

pub(crate) fn opt_bool(input: &Value, key: &str) -> Result<bool, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{key}` must be true or false")),
    }
}

/// At most 80 characters, first line only: the status-line target.
pub(crate) fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() > 80 {
        let mut s: String = line.chars().take(79).collect();
        s.push('…');
        s
    } else {
        line.to_string()
    }
}

/// `n` lines of text: the number of lines a diff counts.
pub(crate) fn line_count(text: &str) -> usize {
    text.lines().count()
}

/// Writes `bytes` to `path` through a temporary file in the same folder, then renames it into
/// place. An existing file keeps its permissions.
pub(crate) fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = dir.join(format!(
        ".{name}.teff-{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
