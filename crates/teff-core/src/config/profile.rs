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
pub fn tier_of(profile: Profile, role: Role) -> Tier {
    match profile {
        Profile::Economy => match role {
            Role::Orchestrator | Role::Reviewer => Tier::Lead,
            Role::Implementor | Role::Worker | Role::Utility => Tier::Worker,
        },
        Profile::Balanced => match role {
            Role::Orchestrator | Role::Implementor | Role::Reviewer => Tier::Lead,
            Role::Worker | Role::Utility => Tier::Worker,
        },
        Profile::Quality => Tier::Lead,
    }
}

/// The fallback chain of `role` under `profile`, first link first.
pub fn slots(profile: Profile, role: Role) -> &'static [Slot] {
    match profile {
        Profile::Economy => match role {
            Role::Implementor | Role::Utility => &[Slot::Own, Slot::Worker, Slot::Default],
            _ => &[Slot::Own, Slot::Default],
        },
        Profile::Balanced => match role {
            Role::Orchestrator => &[Slot::Own, Slot::Implementor, Slot::Default],
            Role::Utility => &[Slot::Own, Slot::Worker, Slot::Default],
            _ => &[Slot::Own, Slot::Default],
        },
        Profile::Quality => match role {
            Role::Worker => &[Slot::Default],
            _ => &[Slot::Own, Slot::Default],
        },
    }
}

/// The first non-empty list along `slots(wf.profile, role)`; an own list always wins.
pub fn models_for(wf: &Workflow, role: Role) -> Result<&[ModelRef], NoModel> {
    let r = &wf.roles;
    let chain: Vec<&Vec<ModelRef>> = slots(wf.profile, role)
        .iter()
        .map(|slot| match slot {
            Slot::Own => match role {
                Role::Orchestrator => &r.orchestrator,
                Role::Implementor => &r.implementor,
                Role::Worker => &r.worker,
                Role::Reviewer => &r.reviewer,
                Role::Utility => &r.utility,
            },
            Slot::Implementor => &r.implementor,
            Slot::Worker => &r.worker,
            Slot::Default => &r.default,
        })
        .collect();
    match chain.iter().find(|l| !l.is_empty()) {
        Some(list) => Ok(list.as_slice()),
        None => Err(NoModel {
            role,
            hint: format!(
                "no model is set for the {role} role and no default model; set one with /model default"
            ),
        }),
    }
}

/// `list` with the models of a provider other than the writer's first, in their order, then the rest.
pub fn verifier_order(list: &[ModelRef], writer: &ModelRef) -> Vec<ModelRef> {
    let (other, same): (Vec<ModelRef>, Vec<ModelRef>) =
        list.iter().cloned().partition(|m| m.provider != writer.provider);
    other.into_iter().chain(same).collect()
}

/// The reviewer's models for a run written by `writer`: another vendor first under Quality.
pub fn reviewer_models(wf: &Workflow, writer: &ModelRef) -> Vec<ModelRef> {
    let plain = wf.models_for(Role::Reviewer).map(<[ModelRef]>::to_vec).unwrap_or_default();
    if wf.profile == Profile::Quality {
        verifier_order(&plain, writer)
    } else {
        plain
    }
}
