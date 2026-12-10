//! Waves from the plan: dependency layers, write-set overlap and the size rules.

use teff_gate::plan::{AfterError, Plan, TaskPlan, inside, layers};

use super::{Wave, WaveError, WavePlan};
use crate::config::WavesCfg;

/// Whether two tasks may change the same file or folder.
fn overlap(a: &TaskPlan, b: &TaskPlan) -> bool {
    a.write_set.iter().any(|x| b.write_set.iter().any(|y| inside(x, std::slice::from_ref(y)) || inside(y, std::slice::from_ref(x))))
}

/// A layer into groups whose write sets are pairwise disjoint; the overlapping tasks wait in later groups.
fn disjoint(layer: Vec<&TaskPlan>) -> Vec<Vec<&TaskPlan>> {
    let mut groups = Vec::new();
    let mut rest = layer;
    while !rest.is_empty() {
        let (mut group, mut later): (Vec<&TaskPlan>, Vec<&TaskPlan>) = (Vec::new(), Vec::new());
        for task in rest {
            if group.iter().any(|g| overlap(g, task)) {
                later.push(task);
            } else {
                group.push(task);
            }
        }
        groups.push(group);
        rest = later;
    }
    groups
}

/// A group of more than `max` tasks into the fewest chunks of about equal size.
fn split(group: Vec<&TaskPlan>, max: usize) -> Vec<Vec<&TaskPlan>> {
    if group.len() <= max {
        return vec![group];
    }
    let chunks = group.len().div_ceil(max);
    let size = group.len().div_ceil(chunks);
    group.chunks(size).map(|c| c.to_vec()).collect()
}

// [SOT:wf:waves] S1: topological layers by `after`, overlapping write sets move later, split above `max_units`.
pub fn plan_waves(plan: &Plan, cfg: &WavesCfg) -> Result<WavePlan, WaveError> {
    let order = layers(plan).map_err(|e| match e {
        AfterError::Unknown { task, after } => WaveError::UnknownAfter { task, after },
        AfterError::Cycle(ring) => WaveError::Cycle(ring),
    })?;
    let max = cfg.max_units.max(1) as usize;
    let mut out = WavePlan::default();
    for layer in order {
        let tasks: Vec<&TaskPlan> = layer.into_iter().map(|i| &plan.tasks[i]).collect();
        for group in disjoint(tasks) {
            for chunk in split(group, max) {
                let id = format!("W{}", out.waves.len() + 1);
                out.waves.push(Wave { id, tasks: chunk.iter().map(|t| t.id.clone()).collect(), base_sha: String::new() });
            }
        }
    }
    if cfg.enforce != "off" {
        let small: Vec<String> = out
            .waves
            .iter()
            .filter(|w| w.tasks.len() < cfg.min_units as usize)
            .map(|w| format!("wave {} holds {} of the {} tasks a wave should hold at least", w.id, w.tasks.len(), cfg.min_units))
            .collect();
        if cfg.enforce == "block" && !small.is_empty() {
            return Err(WaveError::Refused(small.join("; ")));
        }
        out.findings = small;
    }
    Ok(out)
}
