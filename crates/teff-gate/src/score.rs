use crate::result::{Behaviour, GateResult, GateVerdict, Missing, Phase};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct GateConfig {
    pub pass: f32,
    pub fill: f32,
    pub max_fill_rounds: u32,
    pub max_replans: u32,
}
impl Default for GateConfig {
    fn default() -> Self {
        Self {
            pass: 0.85,
            fill: 0.75,
            max_fill_rounds: 2,
            max_replans: 2,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Attempt {
    pub fill_rounds: u32,
    pub replans: u32,
}

pub fn behaviour(verdict: GateVerdict, weight: f32, cfg: &GateConfig, at: Attempt) -> Behaviour {
    if verdict == GateVerdict::Yes {
        if weight >= cfg.pass {
            return Behaviour::Proceed;
        }
        if weight >= cfg.fill && at.fill_rounds < cfg.max_fill_rounds {
            return Behaviour::FillGaps;
        }
    }
    if at.replans >= cfg.max_replans {
        Behaviour::Escalate
    } else {
        Behaviour::Replan
    }
}

pub(crate) fn start(phase: Phase) -> GateResult {
    GateResult {
        phase,
        verdict: GateVerdict::Yes,
        weight: 1.0,
        behaviour: Behaviour::Proceed,
        hard: vec![],
        soft: vec![],
        missing: vec![],
        conflicts: vec![],
        evidence_refs: vec![],
        notes: vec![],
    }
}
pub(crate) fn finish(mut r: GateResult, cfg: &GateConfig, at: Attempt) -> GateResult {
    r.verdict = if r.hard.iter().all(|c| c.passed) {
        GateVerdict::Yes
    } else {
        GateVerdict::No
    };
    for c in r.soft.iter().filter(|c| {
        !c.passed
            && (c.score.is_none()
                || matches!(
                    c.name.as_str(),
                    "dep_version" | "past_failure" | "change_size" | "lint" | "unrelated_files"
                ))
    }) {
        r.missing.push(Missing {
            check: c.name.clone(),
            detail: c.detail.clone(),
        });
    }
    r.weight = if r.soft.is_empty() {
        r.notes.push("no soft checks".into());
        1.0
    } else {
        r.soft.iter().map(|c| c.score.unwrap_or(0.0)).sum::<f32>() / r.soft.len() as f32
    };
    r.behaviour = behaviour(r.verdict, r.weight, cfg, at);
    r.evidence_refs.sort();
    r.evidence_refs.dedup();
    r
}
