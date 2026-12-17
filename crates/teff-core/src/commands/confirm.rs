//! The confirmation sentences: one place builds them, no caller yet.

use super::model::DEFAULT_ROLE;
use super::settings_index;
use crate::config::Target;

/// Where a change was saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    User,
    Project,
    Session,
}

impl From<Target> for Scope {
    fn from(target: Target) -> Self {
        match target {
            Target::Global => Scope::User,
            Target::Project => Scope::Project,
        }
    }
}

/// Shown after a change to a setting the project's approved surface covers.
pub const TRUSTED_NOTE: &str =
    "This setting is part of the project's approved surface; teff asks for approval again at the next start.";

// [SOT:confirm:sentence] where the change went, as the tail of a sentence.
pub fn scope_phrase(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "saved to user",
        Scope::Project => "saved to project",
        Scope::Session => "this session only",
    }
}

/// `Set Worker model to acme/fast-1 (saved to project)`.
pub fn set(label: &str, value: &str, scope: Scope) -> String {
    format!("Set {label} to {value} ({})", scope_phrase(scope))
}

/// `Worker already uses the Main model`.
pub fn kept(label: &str, value: &str) -> String {
    format!("{label} already uses {value}")
}

/// `Set Reviewer to use the Main model (this session only)`.
pub fn inherits(label: &str, parent: &str, scope: Scope) -> String {
    format!("Set {label} to use the {parent} model ({})", scope_phrase(scope))
}

/// `Cleared Worker model (saved to project)`.
pub fn cleared(label: &str, scope: Scope) -> String {
    format!("Cleared {label} ({})", scope_phrase(scope))
}

/// `Split large plans is now on, for all projects, from the next session`; `later` adds the last part.
pub fn saved(label: &str, value: &str, scope: Scope, later: bool) -> String {
    let place = match scope {
        Scope::User => "for all projects",
        Scope::Project => "for this project",
        Scope::Session => "for this session only",
    };
    let next = if later { ", from the next session" } else { "" };
    format!("{label} is now {value}, {place}{next}")
}

/// `RTK is now off, for this project`.
pub fn toggled(label: &str, on: bool, scope: Scope) -> String {
    saved(label, if on { "on" } else { "off" }, scope, false)
}

/// `API key saved for acme (ends a1b2), stored in the system keychain`; never the key itself.
pub fn key_saved(provider: &str, last4: &str, stored: &str) -> String {
    format!("API key saved for {provider} (ends {last4}), {stored}")
}

/// The human label of a setting.
pub fn label(key: &str) -> String {
    settings_index::title(key)
}

/// The name of an agent type as a sentence shows it: `Worker`, and `Main` for the default role.
pub fn role(name: &str) -> String {
    if name == DEFAULT_ROLE {
        return "Main".to_owned();
    }
    let mut chars = name.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The label of an agent type's model: `Worker model`, `Main model`.
pub fn role_model(name: &str) -> String {
    format!("{} model", role(name))
}
