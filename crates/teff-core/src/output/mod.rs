use teff_provider::Part;

use crate::config::OutputCfg;
use crate::protocol::Role;

// [SOT:output:caps] A zero role cap uses the catalogue maximum; other caps cannot exceed it.
pub fn role_max_output(cfg: &OutputCfg, role: Role, catalogue: Option<u32>) -> Option<u32> {
    let cap = match role {
        Role::Orchestrator => cfg.max_output.orchestrator,
        Role::Implementor => cfg.max_output.implementor,
        Role::Worker => cfg.max_output.worker,
        Role::Reviewer => cfg.max_output.reviewer,
        Role::Utility => cfg.max_output.utility,
    };
    if cap == 0 {
        catalogue
    } else {
        Some(cap.min(catalogue.unwrap_or(cap)))
    }
}

// [SOT:output:strip] Remove only text accompanying tool calls before appending history.
pub fn strip_narration(parts: &[Part], has_calls: bool, cfg: &OutputCfg) -> (Vec<Part>, u64) {
    if !has_calls || cfg.narration != "strip" {
        return (parts.to_vec(), 0);
    }
    let mut removed = 0;
    let kept = parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => {
                removed += text.chars().count() as u64;
                None
            }
            _ => Some(part.clone()),
        })
        .collect();
    (kept, removed)
}

// [SOT:output:continue] Only implementors continue a capped reply, within a bounded chain.
pub fn continue_allowed(cfg: &OutputCfg, role: Role, done: u32) -> bool {
    role == Role::Implementor && done < cfg.continue_max
}

pub const CONTINUE_TEXT: &str = "Your reply stopped at the output limit. Continue exactly where you stopped; do not repeat or summarise what you already wrote.";
