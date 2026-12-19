//! Shared setup for the `tools_*` integration tests: a temporary project, a store, a tool
//! context, and helpers that call a tool the way the engine does.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::protocol::{AgentId, CallId, Role, SessionId};
use teff_core::tool::{AgentInfo, Tool, ToolCx, ToolOutput, WriteSet};
use teff_core::tools::BuiltinTools;
use teff_store::{Db, rows};
use tempfile::TempDir;
use tokio::sync::watch;

pub struct Env {
    pub tmp: TempDir,
    pub root: PathBuf,
    pub folder: PathBuf,
    pub home: PathBuf,
    pub db: Arc<Db>,
    pub cancel: watch::Sender<bool>,
    pub settings: Arc<Settings>,
}

impl Env {
    pub fn new() -> Self {
        Self::with_settings(settings(Workflow::default()))
    }

    pub fn with_settings(settings: Settings) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = teff_store::project::canonical(tmp.path()).unwrap();
        let root = base.join("proj");
        let folder = base.join("library").join("proj-x");
        let home = base.join("teff-home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let db = Arc::new(Db::open(&folder.join("teff.db")).unwrap());
        let session = rows::Session {
            id: format!("session-{}", root.display()),
            parent_id: None,
            role: "orchestrator".into(),
            agent_name: None,
            provider: None,
            model: None,
            title: None,
            mode: "manual".into(),
            output_style: "concise".into(),
            created_at: 0,
            updated_at: 0,
            ended_at: None,
            handoff_from: None,
            handoff_doc: None,
        };
        db.write(move |tx| rows::insert_session(tx, &session)).unwrap();
        let (cancel, _) = watch::channel(false);
        Env {
            tmp,
            root,
            folder,
            home,
            db,
            cancel,
            settings: Arc::new(settings),
        }
    }

    /// The code index's store.
    pub fn code_db(&self) -> Arc<Db> {
        teff_core::index::open_code(&teff_store::StorePaths::at(&self.folder)).unwrap().db
    }

    /// A tool context for call `call` in turn 1.
    pub fn cx(&self, call: &str) -> ToolCx {
        ToolCx {
            session: SessionId(format!("session-{}", self.root.display())),
            turn: 1,
            call: CallId(call.into()),
            role: Role::Orchestrator,
            agent: None,
            root: self.root.clone(),
            folder: self.folder.clone(),
            db: self.db.clone(),
            settings: self.settings.clone(),
            index: None,
            write_set: None,
            cancel: self.cancel.subscribe(),
            harness: teff_core::config::HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    pub fn agent_cx(&self, call: &str, agent: &str) -> ToolCx {
        let mut cx = self.cx(call);
        cx.agent = Some(AgentId(agent.into()));
        cx
    }

    pub fn with_write_set(&self, call: &str, entries: &[&str]) -> ToolCx {
        let mut cx = self.cx(call);
        cx.write_set = Some(Arc::new(WriteSet {
            entries: entries.iter().map(|s| (*s).to_string()).collect(),
        }));
        cx
    }

    /// The provider as `install` builds it, with `rtk` as the RTK executable.
    pub fn provider(&self, rtk: PathBuf, checks: &[&str]) -> BuiltinTools {
        BuiltinTools::new(
            self.home.clone(),
            rtk,
            checks.iter().map(|c| (*c).to_string()).collect(),
        )
    }

    pub fn no_rtk(&self) -> PathBuf {
        self.tmp.path().join("no-such-rtk")
    }

    pub fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        p
    }
}

pub fn settings(workflow: Workflow) -> Settings {
    Settings {
        config: Config::default(),
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

pub fn session_agent() -> AgentInfo {
    AgentInfo {
        role: Role::Orchestrator,
        depth: 0,
        writes: true,
        mcp: Vec::new(),
        skills: None,
    }
}

pub fn subagent(role: Role, writes: bool) -> AgentInfo {
    AgentInfo {
        role,
        depth: 1,
        writes,
        mcp: Vec::new(),
        skills: None,
    }
}

pub fn names(tools: &[Arc<dyn Tool>]) -> Vec<String> {
    tools.iter().map(|t| t.def().name.clone()).collect()
}

pub fn tool(tools: &[Arc<dyn Tool>], name: &str) -> Arc<dyn Tool> {
    tools
        .iter()
        .find(|t| t.def().name == name)
        .unwrap_or_else(|| panic!("no tool named {name}"))
        .clone()
}

/// The session's tools from a provider with no RTK.
pub fn session_tools(env: &Env) -> Vec<Arc<dyn Tool>> {
    use teff_core::tool::ToolProvider;
    env.provider(env.no_rtk(), &[]).tools(&session_agent())
}

/// The call site in miniature: `actions`, then `call`. An `actions` error is the result.
pub async fn run(t: &Arc<dyn Tool>, input: Value, cx: &ToolCx) -> ToolOutput {
    match t.actions(&input, cx) {
        Ok(_) => t.call(input, cx).await,
        Err(e) => ToolOutput::failed(e),
    }
}

pub fn lines(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

pub fn read_to_string(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

/// The reason of a guard refusal; panics on any other error.
pub fn refusal(e: teff_core::tool::ActionError) -> String {
    match e {
        teff_core::tool::ActionError::Refused { reason } => reason,
        other => panic!("expected a guard refusal, got {other:?}"),
    }
}

/// The message of an argument error; panics on a refusal.
pub fn invalid(e: teff_core::tool::ActionError) -> String {
    match e {
        teff_core::tool::ActionError::Invalid(message) => message,
        other => panic!("expected an argument error, got {other:?}"),
    }
}
