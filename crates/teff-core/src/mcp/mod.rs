//! The MCP client (plan section 15): servers from config, connections over `rmcp`, a tool
//! catalogue, two fixed tools (`mcp_schema`, `mcp_call`), names-only prompt cost, three
//! permission layers, description pins, results wrapped as data, `/mcp` and the
//! `teff mcp` edits.

use std::sync::Arc;

use crate::engine::EngineBuilder;
use crate::session::Prepared;

mod catalogue;
mod connect;
mod decide;
mod defs;
mod hub;
mod menu;
mod pins;
mod tools;
mod wrap;

pub use catalogue::{Pin, ToolInfo, schema_hash};
pub use decide::{HubDecider, decide, trusted_read_only};
pub use defs::{
    AddRequest, ServerDef, ServerSource, add_server, check_literal_secret, expand_vars,
    load_defs, remove_server, server_file, server_names_in,
};
pub use hub::{CONNECT_TIMEOUT, CallResult, McpError, McpHub, ServerState};
pub use menu::{McpCommand, SERVERS_MENU, TOOLS_MENU};
pub use pins::{ChangeNotice, PinHook};
pub use tools::{CALL, McpTools, NamesPart, SCHEMA, visible_servers};
pub use wrap::{omitted, render_result};

/// Wires the MCP client into a session: the hub (connecting enabled servers in the
/// background), the names prefix part, the two tools, the pin hook, the policy's decider and
/// `/mcp`.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let Some(db) = b.db().cloned() else { return };
    let hub = McpHub::new(&p.settings, &p.home, &p.project.root, db);
    if tokio::runtime::Handle::try_current().is_ok() {
        let connecting = hub.clone();
        tokio::spawn(async move { connecting.connect_enabled().await });
    }
    b.prefix_part(Arc::new(NamesPart::new(hub.clone())));
    b.tools(Arc::new(McpTools::new(hub.clone())));
    b.hook(Arc::new(PinHook::new(hub.clone())));
    b.call_guard(Arc::new(ChangeNotice::new(hub.clone())));
    if let Some(plan) = b.get::<crate::plan_gate::PlanGate>() {
        plan.set_mcp_read_only(hub.clone());
    }
    if let Some(policy) = b.get::<crate::policy::Policy>() {
        policy.set_mcp_decider(Arc::new(HubDecider::new(hub.clone())));
    }
    if let Some(registry) = b.get::<crate::commands::Registry>() {
        registry.register(Arc::new(McpCommand::new(hub.clone(), p.home.clone())));
    }
    b.put(hub);
}

impl crate::plan_gate::McpReadOnly for McpHub {
    fn read_only(&self, server: &str, tool: &str) -> Option<bool> {
        let def = self.def(server)?;
        let info = self.tool(server, tool)?;
        Some(trusted_read_only(&def, &info))
    }
}
