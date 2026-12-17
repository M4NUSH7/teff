//! Hook events, replies and the bus that merges them (plan section 13). The external runner
//! is `03-permissions-hooks`; the built-ins of this deliverable are in [`builtin`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use teff_store::{Db, new_id, now_ms, rows};

use crate::protocol::{AgentId, CallId, GateVerdict, Role, SessionId, ToolStatus};

pub mod builtin;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HookEvent {
    SessionStart {
        session: SessionId,
        project: String,
        root: String,
        resumed: bool,
    },
    UserPrompt {
        session: SessionId,
        turn: u32,
        prompt: String,
    },
    PreTool {
        session: SessionId,
        turn: u32,
        call: CallId,
        role: Role,
        tool: String,
        input: Value,
    },
    /// `paths` are the project-relative paths the call touched or acted on; `touched` is the
    /// subset it changed. The byte counts and `compression` are the call's output sizes and
    /// compression method, for the fact writer; they are additive and may be absent.
    PostTool {
        session: SessionId,
        turn: u32,
        call: CallId,
        role: Role,
        tool: String,
        input: Value,
        status: ToolStatus,
        exit_code: Option<i32>,
        summary: Option<String>,
        error: Option<String>,
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        touched: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_before: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_after: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compression: Option<String>,
    },
    GateResult {
        session: SessionId,
        turn: u32,
        /// `plan`, `action` or `review`.
        stage: String,
        verdict: GateVerdict,
        weight: f32,
        missing: Vec<String>,
        conflicts: Vec<String>,
    },
    SubagentStart {
        session: SessionId,
        agent: AgentId,
        role: Role,
        brief: String,
    },
    SubagentStop {
        session: SessionId,
        agent: AgentId,
        ok: bool,
        summary: String,
    },
    PreGit {
        session: SessionId,
        /// `branch`, `commit`, `push` or `stash`.
        action: String,
        args: Vec<String>,
        message: Option<String>,
    },
    PreCompact {
        session: SessionId,
        context_used: f32,
    },
    TurnEnd {
        session: SessionId,
        turn: u32,
    },
    SessionEnd {
        session: SessionId,
    },
    /// A milestone checkpoint: its 1-based index and the commit it made, when it made one.
    Checkpoint {
        session: SessionId,
        milestone: u32,
        commit: Option<String>,
    },
    /// A memory entry was written: its id and kind.
    MemoryWrite {
        session: SessionId,
        id: String,
        kind: String,
    },
}

/// The event names of `config.toml`'s `event` key, in snake case.
// [SOT:hooks:events] The thirteen hook events; `is_boundary` marks where an agent hook may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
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

impl HookKind {
    /// Every event, in the order the `event` key lists them.
    pub const ALL: [HookKind; 13] = [
        HookKind::SessionStart,
        HookKind::UserPrompt,
        HookKind::PreTool,
        HookKind::PostTool,
        HookKind::GateResult,
        HookKind::SubagentStart,
        HookKind::SubagentStop,
        HookKind::PreGit,
        HookKind::PreCompact,
        HookKind::TurnEnd,
        HookKind::SessionEnd,
        HookKind::Checkpoint,
        HookKind::MemoryWrite,
    ];

    /// One line: when the event fires and what its JSON carries.
    pub fn doc(self) -> &'static str {
        match self {
            HookKind::SessionStart => "Fires when a session starts or resumes; JSON carries session, project, root, resumed.",
            HookKind::UserPrompt => "Fires when the user sends a prompt; JSON carries session, turn, prompt.",
            HookKind::PreTool => "Fires before a tool call and may block or rewrite it; JSON carries session, turn, call, role, tool, input.",
            HookKind::PostTool => "Fires after a tool call; JSON carries session, turn, call, role, tool, input, status, exit_code, summary, error, paths.",
            HookKind::GateResult => "Fires when a gate gives a verdict; JSON carries session, turn, stage, verdict, weight, missing, conflicts.",
            HookKind::SubagentStart => "Fires when a subagent starts; JSON carries session, agent, role, brief.",
            HookKind::SubagentStop => "Fires when a subagent stops; JSON carries session, agent, ok, summary.",
            HookKind::PreGit => "Fires before a git action and may block or rewrite it; JSON carries session, action, args, message.",
            HookKind::PreCompact => "Fires before the context is compacted; JSON carries session, context_used.",
            HookKind::TurnEnd => "Fires when a turn ends; JSON carries session, turn.",
            HookKind::SessionEnd => "Fires when a session ends; JSON carries session.",
            HookKind::Checkpoint => "Fires when a milestone checkpoint completes; JSON carries session, milestone (1-based), commit (null when none was made).",
            HookKind::MemoryWrite => "Fires when a memory entry is written; JSON carries session, id, kind.",
        }
    }

    /// Whether an agent hook may run on the event.
    pub fn is_boundary(self) -> bool {
        matches!(
            self,
            HookKind::TurnEnd | HookKind::Checkpoint | HookKind::PreCompact | HookKind::SessionEnd | HookKind::SubagentStop
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            HookKind::SessionStart => "session_start",
            HookKind::UserPrompt => "user_prompt",
            HookKind::PreTool => "pre_tool",
            HookKind::PostTool => "post_tool",
            HookKind::GateResult => "gate_result",
            HookKind::SubagentStart => "subagent_start",
            HookKind::SubagentStop => "subagent_stop",
            HookKind::PreGit => "pre_git",
            HookKind::PreCompact => "pre_compact",
            HookKind::TurnEnd => "turn_end",
            HookKind::SessionEnd => "session_end",
            HookKind::Checkpoint => "checkpoint",
            HookKind::MemoryWrite => "memory_write",
        }
    }
}

impl HookEvent {
    pub fn kind(&self) -> HookKind {
        match self {
            HookEvent::SessionStart { .. } => HookKind::SessionStart,
            HookEvent::UserPrompt { .. } => HookKind::UserPrompt,
            HookEvent::PreTool { .. } => HookKind::PreTool,
            HookEvent::PostTool { .. } => HookKind::PostTool,
            HookEvent::GateResult { .. } => HookKind::GateResult,
            HookEvent::SubagentStart { .. } => HookKind::SubagentStart,
            HookEvent::SubagentStop { .. } => HookKind::SubagentStop,
            HookEvent::PreGit { .. } => HookKind::PreGit,
            HookEvent::PreCompact { .. } => HookKind::PreCompact,
            HookEvent::TurnEnd { .. } => HookKind::TurnEnd,
            HookEvent::SessionEnd { .. } => HookKind::SessionEnd,
            HookEvent::Checkpoint { .. } => HookKind::Checkpoint,
            HookEvent::MemoryWrite { .. } => HookKind::MemoryWrite,
        }
    }

    /// The tool name, for `PreTool` and `PostTool`.
    pub fn tool(&self) -> Option<&str> {
        match self {
            HookEvent::PreTool { tool, .. } | HookEvent::PostTool { tool, .. } => Some(tool),
            _ => None,
        }
    }

    pub fn session(&self) -> &SessionId {
        match self {
            HookEvent::SessionStart { session, .. }
            | HookEvent::UserPrompt { session, .. }
            | HookEvent::PreTool { session, .. }
            | HookEvent::PostTool { session, .. }
            | HookEvent::GateResult { session, .. }
            | HookEvent::SubagentStart { session, .. }
            | HookEvent::SubagentStop { session, .. }
            | HookEvent::PreGit { session, .. }
            | HookEvent::PreCompact { session, .. }
            | HookEvent::TurnEnd { session, .. }
            | HookEvent::SessionEnd { session }
            | HookEvent::Checkpoint { session, .. }
            | HookEvent::MemoryWrite { session, .. } => session,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HookReply {
    pub decision: Option<HookDecision>,
    pub reason: Option<String>,
    pub input: Option<Value>,
    pub context: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookDecision {
    Allow,
    Ask,
    Deny,
}

impl HookDecision {
    fn strength(self) -> u8 {
        match self {
            HookDecision::Allow => 0,
            HookDecision::Ask => 1,
            HookDecision::Deny => 2,
        }
    }
}

pub trait Hook: Send + Sync {
    fn name(&self) -> &str;
    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool;
    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply>;
}

#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    pub decision: Option<HookDecision>,
    pub reason: Option<String>,
    /// The name of the hook whose decision counts.
    pub by: Option<String>,
    /// The input after every rewrite (`PreTool` only).
    pub input: Option<Value>,
    pub context: Vec<String>,
}

/// Hooks in registration order: built-ins first, then the external runner.
pub struct HookBus {
    hooks: Vec<Arc<dyn Hook>>,
    db: Option<Arc<Db>>,
}

impl HookBus {
    /// `db` receives an `errors` row (`kind = 'hook'`) for a hook that panics.
    pub fn new(hooks: Vec<Arc<dyn Hook>>, db: Option<Arc<Db>>) -> Self {
        HookBus { hooks, db }
    }

    /// Runs every interested hook. Each `PreTool` hook sees the input as rewritten by the
    /// ones before it; the strongest decision wins (`Deny` over `Ask` over `Allow`), its
    /// reason kept; contexts are collected in order. `decision` counts only for `UserPrompt`,
    /// `PreTool` and `PreGit`, `input` for `PreTool` and `PreGit`.
    pub async fn fire(&self, ev: &HookEvent) -> HookOutcome {
        let kind = ev.kind();
        let honours_decision = matches!(
            kind,
            HookKind::UserPrompt | HookKind::PreTool | HookKind::PreGit
        );
        let mut out = HookOutcome::default();
        let mut current = ev.clone();
        for hook in &self.hooks {
            let wanted = catch_unwind(AssertUnwindSafe(|| hook.wants(kind, current.tool())));
            if !wanted.unwrap_or(false) {
                continue;
            }
            let reply = self.run_one(hook, &current).await;
            if let Some(ctx) = reply.context.filter(|c| !c.is_empty()) {
                out.context.push(ctx);
            }
            if honours_decision
                && let Some(d) = reply.decision
                && out.decision.is_none_or(|have| d.strength() > have.strength())
            {
                out.decision = Some(d);
                out.reason = reply.reason;
                out.by = Some(hook.name().to_string());
            }
            if let Some(input) = reply.input {
                match &mut current {
                    HookEvent::PreTool { input: slot, .. } => {
                        slot.clone_from(&input);
                        out.input = Some(input);
                    }
                    HookEvent::PreGit { message, .. } => {
                        if let Some(renamed) = input.get("message").and_then(Value::as_str) {
                            *message = Some(renamed.to_string());
                        }
                        if let Some(keys) = input.as_object() {
                            let merged = out.input.get_or_insert_with(|| Value::Object(Default::default()));
                            if let Some(merged) = merged.as_object_mut() {
                                merged.extend(keys.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    async fn run_one(&self, hook: &Arc<dyn Hook>, ev: &HookEvent) -> HookReply {
        let fut = catch_unwind(AssertUnwindSafe(|| hook.run(ev)));
        let reply = match fut {
            Ok(fut) => AssertUnwindSafe(fut).catch_unwind().await.ok(),
            Err(_) => None,
        };
        reply.unwrap_or_else(|| {
            self.log_panic(hook.name(), ev);
            HookReply::default()
        })
    }

    fn log_panic(&self, name: &str, ev: &HookEvent) {
        let Some(db) = &self.db else { return };
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: Some(ev.session().0.clone()),
            kind: "hook".into(),
            code: Some(ev.kind().as_str().into()),
            message: format!("hook `{name}` panicked"),
            context: None,
            created_at: now_ms(),
        };
        db.submit(move |tx| rows::insert_error(tx, &row));
    }
}
