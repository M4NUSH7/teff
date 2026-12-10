//! User-only policy overrides: the input log, a verb prefilter, a yes/no intent check and
//! single-use tokens. The model has no path to any of it (ADR 0013).

use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::commands::Registry;
use crate::engine::EngineBuilder;
use crate::session::Prepared;

pub mod command;
pub mod gate;
pub mod intent;
pub mod log;
pub mod prefilter;
mod token;

pub use command::OverrideCommand;
pub use gate::{OverrideGate, OverrideRow, Pending, TokenInfo};
pub use intent::{AskerIntent, INTENT_MIN_P, IntentOracle, IntentRequest};
pub use log::{InputKind, UserInput, UserInputLog};
pub use prefilter::{Prefilter, Verb, prefilter, verbs_for};

/// The refusals a user may override; a closed list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleId {
    GitPushKind,
    GitPushNever,
    GitProtectDefault,
    DenyRule(String),
}

impl RuleId {
    pub fn as_str(&self) -> String {
        match self {
            RuleId::GitPushKind => "git.push.kind".into(),
            RuleId::GitPushNever => "git.push.never".into(),
            RuleId::GitProtectDefault => "git.protect_default".into(),
            RuleId::DenyRule(pattern) => format!("deny:{pattern}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            RuleId::GitPushKind => "this kind of git push is switched off".into(),
            RuleId::GitPushNever => "git push is set to never".into(),
            RuleId::GitProtectDefault => "the default branch is protected".into(),
            RuleId::DenyRule(pattern) => format!("denied by permissions.deny: {pattern}"),
        }
    }
}

/// A refusal of an overridable rule, as the policy reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub rule: RuleId,
    /// The exact action line shown to the user and the judge.
    pub action: String,
    pub command: Option<String>,
    pub paths: Vec<String>,
    pub detail: String,
}

impl Refused {
    /// Hex SHA-256 of `<kind>|<command or sorted paths>|<rule>`; whitespace in a command does not matter.
    pub fn hash(&self) -> String {
        let (kind, body) = match &self.command {
            Some(command) => ("command", command.split_whitespace().collect::<Vec<_>>().join(" ")),
            None => {
                let mut paths = self.paths.clone();
                paths.sort();
                ("paths", paths.join("\n"))
            }
        };
        let text = format!("{kind}|{body}|{}", self.rule.as_str());
        Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantPath {
    Token,
    Intent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Granted { path: GrantPath },
    Ask { reason: String },
    Refuse { reason: String },
}

/// Creates the input log and the gate, puts both in the builder's slots, and registers `/override`.
pub fn install(b: &mut EngineBuilder, _p: &Prepared) -> Arc<OverrideGate> {
    let log = Arc::new(UserInputLog::new());
    let gate = Arc::new(OverrideGate::new(b.db().cloned(), log.clone()));
    b.put(log);
    b.put(gate.clone());
    if let Some(registry) = b.get::<Registry>() {
        registry.register(Arc::new(OverrideCommand::new(gate.clone())));
    }
    gate
}
