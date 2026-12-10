//! `hooks` keys: one row per field of a `[[hooks]]` entry in both files.

use super::super::{Key, Strict};
use crate::config::rules::{HOOK_EVENTS, HOOK_TIMEOUT, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("hooks.event", HOOK_EVENTS, "Event the hook runs on").trusted(),
        Key::config("hooks.match", ValueKind::Text, "Tool or command pattern the hook applies to").trusted(),
        Key::config("hooks.run", ValueKind::Text, "Command to run").trusted(),
        Key::config("hooks.timeout_ms", HOOK_TIMEOUT, "Milliseconds before the hook is stopped").d_int(5000).trusted(),
        Key::config("hooks.fail_closed", ValueKind::Bool, "On pre_tool and pre_git, a timeout, crash or bad exit denies instead of allowing").d_bool(false).locked(Strict::Bool(true)).trusted(),
        Key::workflow("workflow.hooks.event", HOOK_EVENTS, "Event the hook runs on").trusted(),
        Key::workflow("workflow.hooks.match", ValueKind::Text, "Tool or command pattern the hook applies to").trusted(),
        Key::workflow("workflow.hooks.run", ValueKind::Text, "Command to run").trusted(),
        Key::workflow("workflow.hooks.timeout_ms", HOOK_TIMEOUT, "Milliseconds before the hook is stopped").d_int(5000).trusted(),
        Key::workflow("workflow.hooks.fail_closed", ValueKind::Bool, "On pre_tool and pre_git, a timeout, crash or bad exit denies instead of allowing").d_bool(false).locked(Strict::Bool(true)).trusted(),
    ]
}
