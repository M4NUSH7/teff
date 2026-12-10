//! `mcp` keys: servers in `config.toml`, the role to server map in `workflow.toml`.

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("mcp.servers.*.enabled", ValueKind::Bool, "Off until enabled").d_bool(false).trusted(),
        Key::config("mcp.servers.*.command", ValueKind::Text, "Command that starts a stdio server").trusted(),
        Key::config("mcp.servers.*.args", ValueKind::Text, "Arguments of the command").with_range("string[]").d_list(&[]).trusted(),
        Key::config("mcp.servers.*.url", ValueKind::Text, "Endpoint of an HTTP server").trusted(),
        Key::config("mcp.servers.*.headers.*", ValueKind::Text, "Request header; a credential header is masked when shown").trusted(),
        Key::config("mcp.servers.*.env.*", ValueKind::Text, "Environment variable passed to the server").trusted(),
        Key::config("mcp.servers.*.default", ValueKind::Choice(&["allow", "ask", "deny"]), "What a tool not listed below gets").d_text("ask").trusted(),
        Key::config("mcp.servers.*.allow", ValueKind::Text, "Tool names allowed without asking").with_range("string[]").d_list(&[]).locked(Strict::Subset).trusted(),
        Key::config("mcp.servers.*.ask", ValueKind::Text, "Tool names that ask first").with_range("string[]").d_list(&[]).locked(Strict::Superset).trusted(),
        Key::config("mcp.servers.*.deny", ValueKind::Text, "Tool names always refused").with_range("string[]").d_list(&[]).trusted(),
        Key::config("mcp.servers.*.trust_hints", ValueKind::Bool, "Trust the server's read-only and destructive tool hints; off treats every tool as mutating").d_bool(false).locked(Strict::Bool(false)).trusted(),
        Key::workflow("workflow.mcp.*", ValueKind::Text, "Server names a role may see, per role").with_range("string[]").trusted(),
    ]
}
