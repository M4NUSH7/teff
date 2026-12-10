//! `McpHub`: the session's servers, their connections and catalogues, and the write-back of
//! `/mcp` changes. Connections run in the background; a call to a server still connecting
//! waits for it, up to the connect timeout.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use rmcp::model::CallToolRequestParams;
use rmcp::{Peer, RoleClient};
use serde_json::Value;
use teff_store::Db;
use tokio::sync::watch;

use super::catalogue::{NamesCache, Pin, ToolInfo, schema_hash};
use super::connect::{self, Connection};
use super::defs::{ServerDef, load_defs, setting_name, write_key};
use super::pins;
use crate::config::{Settings, TeffHome};
use crate::exec::ProcessOwner;
use crate::policy::McpSetting;

/// Per server, from spawn to the tool list (plan section 15).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerState {
    Disabled,
    Connecting,
    Connected { tools: usize },
    Failed { error: String },
}

impl ServerState {
    /// `off`, `connecting`, `on 12 tools`, `error: ...`.
    pub fn label(&self) -> String {
        match self {
            ServerState::Disabled => "off".into(),
            ServerState::Connecting => "connecting".into(),
            ServerState::Connected { tools } => {
                format!("on {tools} tool{}", if *tools == 1 { "" } else { "s" })
            }
            ServerState::Failed { error } => {
                format!("error: {}", error.lines().next().unwrap_or(""))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum McpError {
    #[error("no mcp server named {0}")]
    UnknownServer(String),
    #[error("server {0} disabled")]
    Disabled(String),
    #[error("server {server} is not connected: {error}")]
    NotConnected { server: String, error: String },
    #[error("{server} has no tool {tool}; its tools: {known}")]
    UnknownTool { server: String, tool: String, known: String },
    #[error("{0}")]
    Call(String),
    #[error("cancelled")]
    Cancelled,
}

/// A tool call's result as the server sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct CallResult {
    /// `CallToolResult` as JSON (`content`, `structuredContent`, `isError`).
    pub raw: Value,
    pub is_error: bool,
}

struct Slot {
    def: ServerDef,
    state: ServerState,
    tools: Vec<ToolInfo>,
    peer: Option<Peer<RoleClient>>,
    conn: Option<Connection>,
    owner: Option<Arc<ProcessOwner>>,
    /// Bumped by every connect and toggle; a connect that finds it moved is discarded.
    generation: u64,
}

impl Slot {
    fn disconnect(&mut self) {
        self.peer = None;
        self.conn = None;
        if let Some(owner) = self.owner.take() {
            owner.sweep();
        }
    }
}

pub struct McpHub {
    me: Weak<McpHub>,
    root: PathBuf,
    db: Arc<Db>,
    slots: Mutex<BTreeMap<String, Slot>>,
    /// Servers enabled when the session opened, in name order.
    open_enabled: Vec<String>,
    /// `workflow.mcp`: role to the servers it may see.
    roles: BTreeMap<String, Vec<String>>,
    names: NamesCache,
    warnings: Vec<String>,
    timeout: Mutex<Duration>,
    changed: watch::Sender<u64>,
    /// Changed descriptions already announced this session.
    noticed: Mutex<HashSet<(String, String)>>,
}

impl McpHub {
    pub fn new(settings: &Settings, home: &TeffHome, root: &Path, db: Arc<Db>) -> Arc<Self> {
        let (defs, warnings) = load_defs(settings, home, root);
        let open_enabled = defs.iter().filter(|d| d.enabled).map(|d| d.name.clone()).collect();
        let slots = defs
            .into_iter()
            .map(|def| {
                let state = if def.enabled { ServerState::Connecting } else { ServerState::Disabled };
                let slot = Slot {
                    def,
                    state,
                    tools: Vec::new(),
                    peer: None,
                    conn: None,
                    owner: None,
                    generation: 0,
                };
                (slot.def.name.clone(), slot)
            })
            .collect();
        Arc::new_cyclic(|me| McpHub {
            me: me.clone(),
            root: root.to_path_buf(),
            db,
            slots: Mutex::new(slots),
            open_enabled,
            roles: settings.workflow.mcp.clone(),
            names: NamesCache::at(&home.cache()),
            warnings,
            timeout: Mutex::new(CONNECT_TIMEOUT),
            changed: watch::channel(0).0,
            noticed: Mutex::new(HashSet::new()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn notify(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    /// The per-server connect timeout (30 s; tests shorten it).
    pub fn set_connect_timeout(&self, d: Duration) {
        *self.timeout.lock().unwrap_or_else(|p| p.into_inner()) = d;
    }

    fn connect_timeout(&self) -> Duration {
        *self.timeout.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Load warnings: a broken `mcp.json`, a server without `command` or `url`.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Servers enabled at session open.
    pub fn enabled_at_open(&self) -> &[String] {
        &self.open_enabled
    }

    /// `workflow.mcp`.
    pub fn role_map(&self) -> &BTreeMap<String, Vec<String>> {
        &self.roles
    }

    /// Connects every enabled server at once, each within the timeout. A failure marks that
    /// server failed; nothing else is affected.
    pub async fn connect_enabled(&self) {
        let enabled: Vec<String> = self
            .lock()
            .values()
            .filter(|s| s.def.enabled && s.peer.is_none())
            .map(|s| s.def.name.clone())
            .collect();
        futures_util::future::join_all(enabled.iter().map(|n| self.connect_one(n))).await;
    }

    async fn connect_one(&self, name: &str) {
        let (def, generation) = {
            let mut slots = self.lock();
            let Some(slot) = slots.get_mut(name) else { return };
            slot.disconnect();
            slot.generation += 1;
            slot.state = ServerState::Connecting;
            (slot.def.clone(), slot.generation)
        };
        self.notify();
        let owner = match ProcessOwner::new(&format!("mcp-{name}")) {
            Ok(o) => Arc::new(o),
            Err(e) => return self.fail(name, generation, format!("cannot own processes: {e}")),
        };
        let timeout = self.connect_timeout();
        let outcome = tokio::time::timeout(timeout, connect::connect(&def, &self.root, &owner)).await;
        let (conn, mut tools) = match outcome {
            Ok(Ok(done)) => done,
            Ok(Err(e)) => {
                owner.sweep();
                return self.fail(name, generation, e);
            }
            Err(_) => {
                owner.sweep();
                return self.fail(name, generation, format!("timed out after {} s", timeout.as_secs()));
            }
        };
        let db = self.db.clone();
        let server = name.to_string();
        let stored = tokio::task::spawn_blocking(move || pins::load(&db, &server))
            .await
            .unwrap_or_default();
        for t in &mut tools {
            t.pin = match stored.get(&t.name) {
                None => Pin::Unpinned,
                Some((sha, _)) if *sha == t.hash => Pin::Pinned,
                // A pin saved before annotations joined the hash is unchanged: re-pin it silently.
                Some((sha, _)) if *sha == schema_hash(&t.name, &t.description, &t.schema) => {
                    pins::save(&self.db, name, &t.name, &t.hash, &t.description);
                    Pin::Pinned
                }
                Some((_, old)) => Pin::Changed { old: old.clone() },
            };
        }
        let mut slots = self.lock();
        let Some(slot) = slots.get_mut(name) else { return };
        if slot.generation != generation || !slot.def.enabled {
            drop(slots);
            owner.sweep();
            return;
        }
        self.names.put(&def.identity(), tools.iter().map(|t| t.name.clone()).collect());
        slot.state = ServerState::Connected { tools: tools.len() };
        slot.tools = tools;
        slot.peer = Some(conn.service.peer().clone());
        slot.conn = Some(conn);
        slot.owner = Some(owner);
        drop(slots);
        self.notify();
    }

    fn fail(&self, name: &str, generation: u64, error: String) {
        let mut slots = self.lock();
        if let Some(slot) = slots.get_mut(name)
            && slot.generation == generation
            && slot.def.enabled
        {
            slot.state = ServerState::Failed { error };
            slot.disconnect();
        }
        drop(slots);
        self.notify();
    }

    pub fn servers(&self) -> Vec<(ServerDef, ServerState)> {
        self.lock().values().map(|s| (s.def.clone(), s.state.clone())).collect()
    }

    pub fn def(&self, server: &str) -> Option<ServerDef> {
        self.lock().get(server).map(|s| s.def.clone())
    }

    pub fn state(&self, server: &str) -> Option<ServerState> {
        self.lock().get(server).map(|s| s.state.clone())
    }

    pub fn tools(&self, server: &str) -> Vec<ToolInfo> {
        self.lock().get(server).map(|s| s.tools.clone()).unwrap_or_default()
    }

    pub fn tool(&self, server: &str, tool: &str) -> Option<ToolInfo> {
        self.lock()
            .get(server)
            .and_then(|s| s.tools.iter().find(|t| t.name == tool).cloned())
    }

    /// The tool names for the prompt: the live catalogue, else the names from the last
    /// connect in any session.
    pub fn names(&self, server: &str) -> Option<Vec<String>> {
        let slots = self.lock();
        let slot = slots.get(server)?;
        if slot.peer.is_some() {
            return Some(slot.tools.iter().map(|t| t.name.clone()).collect());
        }
        let identity = slot.def.identity();
        drop(slots);
        self.names.get(&identity)
    }

    /// Waits while `server` is connecting, up to the connect timeout.
    pub async fn ready(&self, server: &str) -> Result<(), McpError> {
        let mut rx = self.changed.subscribe();
        let deadline = tokio::time::Instant::now() + self.connect_timeout();
        loop {
            match self.state(server) {
                None => return Err(McpError::UnknownServer(server.into())),
                Some(ServerState::Disabled) => return Err(McpError::Disabled(server.into())),
                Some(ServerState::Connected { .. }) => return Ok(()),
                Some(ServerState::Failed { error }) => {
                    return Err(McpError::NotConnected {
                        server: server.into(),
                        error,
                    });
                }
                Some(ServerState::Connecting) => {
                    if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
                        return Err(McpError::NotConnected {
                            server: server.into(),
                            error: "still connecting".into(),
                        });
                    }
                }
            }
        }
    }

    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        args: Value,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<CallResult, McpError> {
        self.ready(server).await?;
        let peer = {
            let slots = self.lock();
            let slot = slots.get(server).ok_or_else(|| McpError::UnknownServer(server.into()))?;
            if !slot.tools.iter().any(|t| t.name == tool) {
                return Err(McpError::UnknownTool {
                    server: server.into(),
                    tool: tool.into(),
                    known: slot.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "),
                });
            }
            slot.peer.clone().ok_or_else(|| McpError::Disabled(server.into()))?
        };
        let mut params = CallToolRequestParams::new(tool.to_string());
        match args {
            Value::Object(map) => params = params.with_arguments(map),
            Value::Null => {}
            _ => return Err(McpError::Call("`arguments` must be an object".into())),
        }
        // A cancelled turn must not reach the server: check first, and poll the cancel arm
        // before the call on every wake.
        if *cancel.borrow() {
            return Err(McpError::Cancelled);
        }
        let call = peer.call_tool(params);
        let result = tokio::select! {
            biased;
            () = wait_cancel(&mut cancel) => return Err(McpError::Cancelled),
            r = call => r,
        };
        match result {
            Ok(r) => Ok(CallResult {
                raw: connect::result_json(&r),
                is_error: r.is_error == Some(true),
            }),
            Err(e) => {
                let message = e.to_string();
                if matches!(e, rmcp::ServiceError::TransportClosed | rmcp::ServiceError::TransportSend(_)) {
                    self.connection_lost(server);
                }
                Err(McpError::Call(format!("{server}/{tool} failed: {message}")))
            }
        }
    }

    fn connection_lost(&self, server: &str) {
        let mut slots = self.lock();
        if let Some(slot) = slots.get_mut(server) {
            let tail = slot.conn.as_ref().map(|c| connect::tail(&c.stderr)).unwrap_or_default();
            let error = if tail.trim().is_empty() {
                "connection closed".to_string()
            } else {
                format!("connection closed\nstderr:\n{tail}")
            };
            slot.state = ServerState::Failed { error };
            slot.disconnect();
        }
        drop(slots);
        self.notify();
    }

    /// Turns a server on or off, writing `enabled` back to its source file. On connects in
    /// the background; off drops the connection and kills its process.
    pub fn set_enabled(&self, server: &str, on: bool) -> Result<(), String> {
        {
            let mut slots = self.lock();
            let slot = slots.get_mut(server).ok_or_else(|| format!("no mcp server named {server}"))?;
            write_key(&slot.def, "enabled", Value::Bool(on))?;
            slot.def.enabled = on;
            slot.generation += 1;
            slot.disconnect();
            slot.tools.clear();
            slot.state = if on { ServerState::Connecting } else { ServerState::Disabled };
        }
        self.notify();
        if on {
            match (self.me.upgrade(), tokio::runtime::Handle::try_current()) {
                (Some(hub), Ok(rt)) => {
                    let name = server.to_string();
                    rt.spawn(async move { hub.connect_one(&name).await });
                }
                _ => {
                    let mut slots = self.lock();
                    if let Some(slot) = slots.get_mut(server) {
                        slot.state = ServerState::Failed {
                            error: "no runtime to connect from".into(),
                        };
                    }
                }
            }
        }
        Ok(())
    }

    /// Puts `tool` on the server's `allow`, `ask` or `deny` list (and off the other two),
    /// written back to its source file.
    pub fn set_tool(&self, server: &str, tool: &str, s: McpSetting) -> Result<(), String> {
        let mut slots = self.lock();
        let slot = slots.get_mut(server).ok_or_else(|| format!("no mcp server named {server}"))?;
        let mut def = slot.def.clone();
        for list in [&mut def.allow, &mut def.ask, &mut def.deny] {
            list.retain(|t| t != tool);
        }
        match s {
            McpSetting::Allow => def.allow.push(tool.to_string()),
            McpSetting::Ask => def.ask.push(tool.to_string()),
            McpSetting::Deny => def.deny.push(tool.to_string()),
        }
        for (key, list) in [("allow", &def.allow), ("ask", &def.ask), ("deny", &def.deny)] {
            let value = Value::Array(list.iter().cloned().map(Value::String).collect());
            write_key(&def, key, value)?;
        }
        slot.def = def;
        Ok(())
    }

    /// Pins the tool's current description (it was approved and ran).
    pub fn pin(&self, server: &str, tool: &str) {
        let info = {
            let mut slots = self.lock();
            let Some(t) = slots
                .get_mut(server)
                .and_then(|s| s.tools.iter_mut().find(|t| t.name == tool))
            else {
                return;
            };
            if t.pin == Pin::Pinned {
                return;
            }
            t.pin = Pin::Pinned;
            t.clone()
        };
        pins::save(&self.db, server, &info.name, &info.hash, &info.description);
    }

    /// Changed tools not announced yet: (server, tool, old, new). Marks them announced.
    pub fn take_changed(&self) -> Vec<(String, String, String, String)> {
        let mut found = Vec::new();
        let slots = self.lock();
        let mut noticed = self.noticed.lock().unwrap_or_else(|p| p.into_inner());
        for slot in slots.values() {
            for t in &slot.tools {
                if let Pin::Changed { old } = &t.pin
                    && noticed.insert((slot.def.name.clone(), t.name.clone()))
                {
                    found.push((slot.def.name.clone(), t.name.clone(), old.clone(), t.description.clone()));
                }
            }
        }
        found
    }

    /// Drops every connection and kills every server process (session end).
    pub fn shutdown(&self) {
        let mut slots = self.lock();
        for slot in slots.values_mut() {
            slot.generation += 1;
            slot.disconnect();
        }
    }

    /// One row per tool for `/mcp`: name, setting, tags; a hint the server did not state shows as `(default)`.
    pub fn tool_rows(&self, server: &str) -> Vec<(String, &'static str, Vec<String>)> {
        let Some(def) = self.def(server) else { return Vec::new() };
        self.tools(server)
            .into_iter()
            .map(|t| {
                let s = super::decide::listed(&def, &t.name);
                let note = if t.hinted { "" } else { " (default)" };
                let tags = t
                    .tags()
                    .into_iter()
                    .map(|tag| if tag == "changed" { tag.to_string() } else { format!("{tag}{note}") })
                    .collect();
                (t.name.clone(), setting_name(s), tags)
            })
            .collect()
    }
}

impl Drop for McpHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn wait_cancel(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
