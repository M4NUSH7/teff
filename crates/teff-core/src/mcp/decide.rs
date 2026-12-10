//! Tool permissions (plan section 15, layer 2): `deny` > `ask` > `allow` > the server
//! default, then raised and never lowered by a destructive tool (unannotated counts) or a changed description. A
//! disabled or unknown server is denied. The policy applies the mode column on top.

use std::sync::Arc;

use super::catalogue::{Pin, ToolInfo};
use super::defs::ServerDef;
use super::hub::McpHub;
use crate::policy::{McpDecider, McpSetting, rules_glob};

/// The setting the server's lists give `tool`, before any raise.
pub(crate) fn listed(def: &ServerDef, tool: &str) -> McpSetting {
    let hit = |list: &[String]| list.iter().any(|p| rules_glob(p, tool));
    if hit(&def.deny) {
        McpSetting::Deny
    } else if hit(&def.ask) {
        McpSetting::Ask
    } else if hit(&def.allow) {
        McpSetting::Allow
    } else {
        def.default
    }
}

/// The full decision for one tool of a known server; `info` is its catalogue entry when the
/// server is connected.
pub fn decide(def: &ServerDef, tool: &str, info: Option<&ToolInfo>) -> McpSetting {
    if !def.enabled {
        return McpSetting::Deny;
    }
    let s = listed(def, tool);
    let raise = info.is_some_and(|t| t.destructive || matches!(t.pin, Pin::Changed { .. }));
    match s {
        McpSetting::Allow if raise => McpSetting::Ask,
        other => other,
    }
}

/// Whether the plan step may skip `info`: a read-only hint from a server marked `trust_hints`.
pub fn trusted_read_only(def: &ServerDef, info: &ToolInfo) -> bool {
    def.trust_hints && info.read_only
}

/// [`McpDecider`] over the hub's current definitions and catalogue.
pub struct HubDecider {
    hub: Arc<McpHub>,
}

impl HubDecider {
    pub fn new(hub: Arc<McpHub>) -> Self {
        HubDecider { hub }
    }
}

impl McpDecider for HubDecider {
    fn decide(&self, server: &str, tool: &str) -> McpSetting {
        match self.hub.def(server) {
            Some(def) => decide(&def, tool, self.hub.tool(server, tool).as_ref()),
            None => McpSetting::Deny,
        }
    }
}
