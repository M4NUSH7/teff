//! The plan-step judge: one `Use::StepDone` question per step, asked in one batch.

use std::collections::HashMap;
use std::sync::Arc;

use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Card, Decoded, Question};
use teff_gate::templates::{self, TemplateId, Vars};

use super::{ActionRow, StepJudge, cut};

const MAX_STEPS: usize = 10;
const MAX_LINES: usize = 20;
const TEXT_MAX: usize = 100;
/// Tools that only look; the card lists the others first.
const LOOKING: &[&str] = &["read", "search"];

/// Asks the judge about plan steps; unavailable, or with no recorded action, it asks nothing.
pub struct AskerSteps(pub Arc<Asker>);

/// Answers already given, by step text; a step without an entry is unknown.
#[derive(Clone, Debug, Default)]
pub struct Verdicts(HashMap<String, Option<bool>>);

impl Verdicts {
    pub fn answer(&self, step: &str) -> Option<bool> {
        self.0.get(step).copied().flatten()
    }
}

impl StepJudge for Verdicts {
    fn carried_out(&self, step: &str, _actions: &[ActionRow]) -> Option<bool> {
        self.answer(step)
    }
}

impl AskerSteps {
    /// Blocking: one `ask_batch` for at most ten steps.
    pub fn batch(&self, steps: &[String], actions: &[ActionRow]) -> Verdicts {
        let mut out = Verdicts::default();
        let steps: Vec<&String> = steps.iter().take(MAX_STEPS).collect();
        if actions.is_empty() || steps.is_empty() || !self.0.available() {
            return out;
        }
        let items: Vec<(Card, Vec<Question>)> = steps.iter().map(|s| self.rendered(s, actions)).collect();
        for (step, answers) in steps.iter().zip(self.0.ask_batch(Use::StepDone, &items)) {
            let verdict = match answers.first().map(|a| &a.decoded) {
                Some(Decoded::Noul(yes)) => Some(*yes),
                _ => None,
            };
            out.0.insert((*step).clone(), verdict);
        }
        out
    }

    fn rendered(&self, step: &str, actions: &[ActionRow]) -> (Card, Vec<Question>) {
        let acting = actions.iter().filter(|a| !LOOKING.contains(&a.tool.as_str()));
        let mut lines: Vec<String> = acting.take(MAX_LINES).map(line).collect();
        if lines.is_empty() {
            lines = actions.iter().take(MAX_LINES).map(line).collect();
        }
        let rendered = templates::render(
            TemplateId::StepDonePlan,
            &Vars::new(self.0.counter())
                .set("step", one_line(step))
                .list("actions", lines),
        );
        (rendered.card, rendered.questions)
    }
}

impl StepJudge for AskerSteps {
    fn carried_out(&self, step: &str, actions: &[ActionRow]) -> Option<bool> {
        self.batch(&[step.to_string()], actions).answer(step)
    }
}

fn line(a: &ActionRow) -> String {
    let target = cut(&one_line(&a.target), TEXT_MAX);
    format!("{} {target} {}", a.tool, if a.ok { "ok" } else { "failed" }).replace("  ", " ")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
