//! Profiles: a choice of structure (which roles use the lead model, which the worker model), never a model name.

use serde::{Deserialize, Serialize};

use super::workflow::{ModelRef, NoModel, Role, Workflow};

// [SOT:config:profile] `Profile`, `Tier`, `slots`, `models_for`: which role takes the lead model and which the worker model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Economy,
    #[default]
    Balanced,
    Quality,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Economy => "economy",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }

    /// The profile named by `text`; an unknown word lists the three names.
    pub fn parse(text: &str) -> Result<Profile, String> {
        match text {
            "economy" => Ok(Self::Economy),
            "balanced" => Ok(Self::Balanced),
            "quality" => Ok(Self::Quality),
            other => Err(format!("`{other}` is not a profile; use economy, balanced or quality")),
        }
    }
}

/// Which of the two models a role uses: `roles.default` (lead) or `roles.worker` (worker).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Lead,
    Worker,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lead => "lead",
            Self::Worker => "worker",
        }
    }
}

/// One link of a role's fallback chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// The role's own list in `roles`.
    Own,
    /// `roles.implementor`.
    Implementor,
    /// `roles.worker`.
    Worker,
    /// `roles.default`.
    Default,
}

/// The tier a role runs on under `profile`.
pub fn tier_of(_profile: Profile, _role: Role) -> Tier {
    unimplemented!("46-01: profile::tier_of")
}

/// The fallback chain of `role` under `profile`, first link first.
pub fn slots(_profile: Profile, _role: Role) -> &'static [Slot] {
    unimplemented!("46-01: profile::slots")
}

/// The first non-empty list along `slots(wf.profile, role)`; an own list always wins.
pub fn models_for(_wf: &Workflow, _role: Role) -> Result<&[ModelRef], NoModel> {
    unimplemented!("46-01: profile::models_for")
}

/// `list` with the models of a provider other than the writer's first, in their order, then the rest.
pub fn verifier_order(_list: &[ModelRef], _writer: &ModelRef) -> Vec<ModelRef> {
    unimplemented!("46-01: profile::verifier_order")
}

/// The reviewer's models for a run written by `_writer`; neutral until 46-01: the plain list.
pub fn reviewer_models(wf: &Workflow, _writer: &ModelRef) -> Vec<ModelRef> {
    wf.models_for(Role::Reviewer).map(<[ModelRef]>::to_vec).unwrap_or_default()
}
