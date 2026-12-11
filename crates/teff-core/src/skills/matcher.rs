//! Trigger matching per prompt (proposal 8 step 2, plan 16, use 7): BM25 candidates, then
//! The judge picks one or none; only an auto skill with a small body is loaded into the section.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::protocol::{Decoded, Kind, Question};

use super::log::{How, InvocationLog};
use super::{Invocation, Skill, SkillSet};
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::protocol::SessionId;
use crate::tokens;

/// Candidates read for one prompt.
pub const CANDIDATES: usize = 3;
/// The largest body, in tokens, the harness loads without the model asking.
pub const BODY_TOKENS: usize = 2000;
/// Tokens of one judge card.
const CARD_TOKENS: usize = 800;
/// Characters of the prompt kept before the card builder trims by tokens.
const PROMPT_CHARS: usize = 2400;

/// Skills the user asked for with `/<name>`, waiting for the next turn of their session.
#[derive(Default)]
pub struct Armed {
    waiting: Mutex<HashMap<String, Vec<(String, String)>>>,
}

impl Armed {
    /// A command cannot start a turn: the skill and its arguments ride on the next one.
    pub fn arm(&self, session: &SessionId, name: &str, args: &str) {
        let mut waiting = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        waiting.entry(session.0.clone()).or_default().push((name.to_string(), args.trim().to_string()));
    }

    fn take(&self, session: &SessionId) -> Vec<(String, String)> {
        self.waiting.lock().unwrap_or_else(|p| p.into_inner()).remove(&session.0).unwrap_or_default()
    }
}

enum Pick {
    Skill(usize),
    Nothing,
    Unsure,
}

pub struct SkillMatcher {
    skills: SkillSet,
    asker: Option<Arc<Asker>>,
    log: Arc<InvocationLog>,
    armed: Arc<Armed>,
    triggers: Option<Arc<super::triggers::SkillTriggers>>,
}

impl SkillMatcher {
    pub fn new(skills: impl Into<SkillSet>, asker: Option<Arc<Asker>>, log: Arc<InvocationLog>, armed: Arc<Armed>) -> Self {
        SkillMatcher { skills: skills.into(), asker, log, armed, triggers: None }
    }

    /// Attaches the touched-path and stage triggers whose due skills load at a turn start.
    pub fn with_triggers(mut self, triggers: Arc<super::triggers::SkillTriggers>) -> Self {
        self.triggers = Some(triggers);
        self
    }

    /// The section for this turn; `None` when no skill applies.
    pub async fn build(&self, t: &TurnInfo) -> Option<String> {
        let skills = self.skills.get();
        let asked: Vec<String> = self
            .armed
            .take(&t.session)
            .into_iter()
            .filter_map(|(name, args)| {
                let skill = skills.get(&name)?;
                self.log.record(&t.session, t.turn, skill, How::User);
                Some(loaded_section(skill, &args))
            })
            .collect();
        if !asked.is_empty() {
            return Some(asked.join("\n\n"));
        }
        let due = self.triggers.as_ref().map(|tr| tr.due(&t.session, &skills)).unwrap_or_default();
        if !due.is_empty() {
            let mut loaded: Vec<String> = Vec::new();
            let mut named: Vec<String> = Vec::new();
            for name in &due {
                let Some(skill) = skills.get(name) else { continue };
                // At most two triggered bodies load per turn; the rest are named.
                if loads_itself(skill) && loaded.len() < 2 {
                    self.log.record(&t.session, t.turn, skill, How::Auto);
                    loaded.push(loaded_section(skill, ""));
                } else {
                    named.push(skill.name.clone());
                }
            }
            let mut text = loaded.join("\n\n");
            if !named.is_empty() {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&format!("possibly relevant skills: {}; load with the skill tool", named.join(", ")));
            }
            return (!text.is_empty()).then_some(text);
        }
        let found = skills.candidates(&t.prompt, CANDIDATES);
        if found.is_empty() {
            return None;
        }
        match self.pick(&t.prompt, &found).await {
            Pick::Nothing => None,
            Pick::Skill(i) if loads_itself(found[i]) => {
                self.log.record(&t.session, t.turn, found[i], How::Auto);
                Some(loaded_section(found[i], ""))
            }
            Pick::Skill(_) | Pick::Unsure => {
                let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
                Some(format!("possibly relevant skills: {}; load with the skill tool", names.join(", ")))
            }
        }
    }

    /// One `choice` question over the candidates plus `none`.
    async fn pick(&self, prompt: &str, found: &[&Skill]) -> Pick {
        let Some(asker) = self.asker.clone().filter(|a| a.available()) else {
            return Pick::Unsure;
        };
        let mut card = CardBuilder::new(asker.counter(), CARD_TOKENS);
        let prompt: String = prompt.chars().take(PROMPT_CHARS).collect();
        card.field("prompt", &prompt, 1);
        for s in found {
            card.field(&s.name, &s.hook, 2);
        }
        let mut options: Vec<String> = found.iter().map(|s| s.name.clone()).collect();
        options.push("none".into());
        let question = Question {
            kind: Kind::Choice,
            text: "skill: which skill does the prompt need?".into(),
            options,
        };
        let card = card.build();
        let n = found.len();
        let answers = tokio::task::spawn_blocking(move || asker.ask(Use::Skill, &card, &[question]))
            .await
            .unwrap_or_default();
        match answers.first().map(|a| &a.decoded) {
            Some(Decoded::Choice(i)) if *i < n => Pick::Skill(*i),
            Some(Decoded::Choice(_)) => Pick::Nothing,
            _ => Pick::Unsure,
        }
    }
}

/// An auto skill whose body is small enough to load without the model asking.
fn loads_itself(skill: &Skill) -> bool {
    skill.invocation == Invocation::Auto && tokens::count(&skill.body) <= BODY_TOKENS
}

fn loaded_section(skill: &Skill, args: &str) -> String {
    let mut text = format!("skill {} (loaded)\n{}", skill.name, skill.loaded());
    if !args.is_empty() {
        text.push_str(&format!("\narguments: {args}"));
    }
    text
}

impl TurnPart for SkillMatcher {
    fn section(&self) -> DynamicSection {
        DynamicSection::Skills
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(self.build(t))
    }
}
