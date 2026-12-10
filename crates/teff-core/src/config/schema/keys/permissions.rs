//! `permissions` keys of `config.toml`: deny, then ask, then allow.

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("permissions.mode", ValueKind::Choice(&["manual", "auto"]), "manual asks per the lists below; yolo is set per project with /mode").d_text("manual").trusted().hidden(),
        Key::config("permissions.deny", ValueKind::Text, "Patterns always refused; global and project lists are joined").with_range("string[]").d_list(&["shell(rm -rf *)", "shell(git push --force*)"]).trusted().hidden(),
        Key::config("permissions.ask", ValueKind::Text, "Patterns that ask first").with_range("string[]").d_list(&["shell(*)", "write(*)", "edit(*)"]).locked(Strict::Superset).trusted().hidden(),
        Key::config("permissions.allow", ValueKind::Text, "Patterns allowed without asking").with_range("string[]").d_list(&["read(*)", "search(*)", "shell(git status)", "shell(git diff*)"]).locked(Strict::Subset).trusted().hidden(),
    ]
}
