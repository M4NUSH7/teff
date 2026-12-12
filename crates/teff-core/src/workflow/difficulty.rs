//! Task difficulty (plan 7): the weighted static signals, the judge score, and the confidence.

use std::path::Path;

use ignore::gitignore::GitignoreBuilder;
use teff_gate::GateResult;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::plan::TaskPlan;
use teff_gate::protocol::{Decoded, Kind, Question};

use crate::config;

/// Each static signal of a task, 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signals {
    pub files: f32,
    pub lines: f32,
    pub importers: f32,
    pub new_dependency: f32,
    pub risk_path: f32,
    pub prior_failure: f32,
}

/// What the signals read from outside the plan.
pub struct DifficultyCx<'a> {
    pub weights: &'a config::Difficulty,
    /// Largest caller count among the top symbols of a file.
    pub importers: &'a dyn Fn(&str) -> usize,
    /// A recorded failure touched this path.
    pub prior_failure: &'a dyn Fn(&str) -> bool,
}

/// `clamp(sum of weight * signal, 0, 1)` and the signals.
pub fn static_difficulty(task: &TaskPlan, cx: &DifficultyCx<'_>) -> (f32, Signals) {
    let mut globs = GitignoreBuilder::new("");
    for pattern in &cx.weights.risk_patterns {
        let _ = globs.add_line(None, pattern);
    }
    let matcher = globs.build().ok();
    let risky = |entry: &str| {
        let dir = entry.ends_with(['/', '\\']);
        let path = entry.replace('\\', "/");
        let path = path.trim_end_matches('/');
        if path.is_empty() || Path::new(path).has_root() || path.starts_with("..") {
            return false;
        }
        // A folder entry stands for the files below it.
        let probe = if dir { format!("{path}/x") } else { path.to_string() };
        matcher.as_ref().is_some_and(|m| m.matched_path_or_any_parents(&probe, false).is_ignore())
    };
    let set = &task.write_set;
    let signals = Signals {
        files: (set.len() as f32 / 10.0).min(1.0),
        lines: (task.est_lines as f32 / 400.0).min(1.0),
        importers: (set.iter().map(|p| (cx.importers)(p)).max().unwrap_or(0) as f32 / 20.0).min(1.0),
        new_dependency: f32::from(!task.new_dependencies.is_empty()),
        risk_path: f32::from(set.iter().any(|p| risky(p))),
        prior_failure: f32::from(set.iter().any(|p| (cx.prior_failure)(p))),
    };
    let w = cx.weights;
    let score = (w.files as f32 * signals.files
        + w.lines as f32 * signals.lines
        + w.importers as f32 * signals.importers
        + w.new_dependency as f32 * signals.new_dependency
        + w.risk_path as f32 * signals.risk_path
        + w.prior_failure as f32 * signals.prior_failure)
        .clamp(0.0, 1.0);
    (score, signals)
}

/// The judge's five-level score as `level / 4`; `None` without a tier or answer.
pub fn judge_difficulty(asker: &Asker, task: &TaskPlan) -> Option<f32> {
    if !asker.has_model_tier() {
        return None;
    }
    let mut card = CardBuilder::new(asker.counter(), 800);
    card.field("title", &task.title, 4)
        .field("steps", &task.steps.join("; "), 1)
        .field("paths", &task.write_set.join(", "), 2)
        .field("est_lines", &task.est_lines.to_string(), 3);
    if !task.commands.is_empty() {
        card.field("commands", &task.commands.join("; "), 2);
    }
    let q = Question {
        kind: Kind::Score,
        text: "How hard is this task?".into(),
        options: [
            "trivial, one small change",
            "easy, a few clear changes",
            "moderate, several files or some care",
            "hard, wide or delicate change",
            "very hard, risky or far-reaching change",
        ]
        .map(String::from)
        .to_vec(),
    };
    match asker.ask(Use::Difficulty, &card.build(), &[q])[0].decoded {
        Decoded::Score(level) => Some(level.min(4) as f32 / 4.0),
        _ => None,
    }
}

/// The task-level weight: the mean score of the plan gate's soft checks of this task, as the
/// gate computes its own weight; 1 when none were attributed to it.
pub fn confidence(result: &GateResult, task: &str) -> f32 {
    let scores: Vec<f32> = result
        .soft
        .iter()
        .filter(|c| c.task.as_deref() == Some(task))
        .map(|c| c.score.unwrap_or(0.0))
        .collect();
    if scores.is_empty() {
        1.0
    } else {
        scores.iter().sum::<f32>() / scores.len() as f32
    }
}
