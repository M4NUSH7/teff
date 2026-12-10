//! Description pins (plan section 15): a tool's hash and description are pinned when a call
//! to it succeeds; a later change asks again and is announced once with both descriptions.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;
use teff_store::{Db, now_ms};

use super::hub::McpHub;
use crate::engine::{CallGuard, TurnIo};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::{Event, SessionId, TextKind, ToolStatus};

/// Tool name to (sha256, description) for one server.
pub(crate) fn load(db: &Db, server: &str) -> HashMap<String, (String, String)> {
    db.read(|c| {
        let mut stmt = c.prepare("SELECT tool, sha256, description FROM mcp_pins WHERE server = ?1")?;
        let rows = stmt.query_map([server], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<Result<HashMap<_, _>, _>>()?)
    })
    .unwrap_or_default()
}

pub(crate) fn save(db: &Db, server: &str, tool: &str, sha: &str, description: &str) {
    let (server, tool, sha, description) = (server.to_string(), tool.to_string(), sha.to_string(), description.to_string());
    db.submit(move |tx| {
        tx.execute(
            "INSERT INTO mcp_pins (server, tool, sha256, description, approved_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (server, tool) DO UPDATE SET sha256 = excluded.sha256,
               description = excluded.description, approved_at = excluded.approved_at",
            (server, tool, sha, description, now_ms()),
        )?;
        Ok(())
    });
}

/// `PostTool` on `mcp_call` with status `Ok`: pins an unpinned tool or re-pins a changed one.
/// `SessionEnd`: drops every connection and kills the server processes.
pub struct PinHook {
    hub: Arc<McpHub>,
}

impl PinHook {
    pub fn new(hub: Arc<McpHub>) -> Self {
        PinHook { hub }
    }
}

impl Hook for PinHook {
    fn name(&self) -> &str {
        "mcp-pins"
    }

    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        (kind == HookKind::PostTool && tool == Some(super::tools::CALL)) || kind == HookKind::SessionEnd
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            match ev {
                HookEvent::PostTool {
                    input,
                    status: ToolStatus::Ok,
                    ..
                } => {
                    let field = |k: &str| input.get(k).and_then(Value::as_str);
                    if let (Some(server), Some(tool)) = (field("server"), field("tool")) {
                        self.hub.pin(server, tool);
                    }
                }
                HookEvent::SessionEnd { .. } => self.hub.shutdown(),
                _ => {}
            }
            HookReply::default()
        })
    }
}

/// Before a model request: one `Finding` per tool whose description changed since it was
/// approved, with the old and the new description. The approval prompt of its next call
/// names the change again.
pub struct ChangeNotice {
    hub: Arc<McpHub>,
}

impl ChangeNotice {
    pub fn new(hub: Arc<McpHub>) -> Self {
        ChangeNotice { hub }
    }
}

/// The finding text for a changed description.
pub(crate) fn change_text(server: &str, tool: &str, old: &str, new: &str) -> String {
    format!("mcp {server}/{tool} description changed since approval\nold: {old}\nnew: {new}")
}

impl CallGuard for ChangeNotice {
    fn before_call<'a>(&'a self, _session: &'a SessionId, io: &'a TurnIo) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for (server, tool, old, new) in self.hub.take_changed() {
                io.emit(Event::Text {
                    kind: TextKind::Finding,
                    text: change_text(&server, &tool, &old, &new),
                    done: true,
                })
                .await;
            }
            Ok(())
        })
    }
}
