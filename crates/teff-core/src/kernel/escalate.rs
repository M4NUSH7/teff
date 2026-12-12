//! The escalation ladder: effort first, then one consult with the lead, a model switch at the next checkpoint, then a pause.

use serde_json::{Value, json};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, Message, Part};

use super::driver::{StageCx, run_request};
use super::model_gate::ModelGate;
use super::types::Finding;
use super::{plan_file, stage_effort};
use crate::engine::{Turn, TurnIo};
use crate::facts::{Fact, FactKind};
use crate::protocol::{Event, Role};
use crate::utility::{self, Recorder};

/// The rungs in the order they are climbed.
const RUNGS: [Rung; 4] = [Rung::Effort, Rung::Consult, Rung::Switch, Rung::Pause];
/// The bytes of failing evidence the lead is shown.
const EVIDENCE_BYTES: usize = 4096;
/// The model turns of the transcript the lead is shown, and the bytes kept of each part.
const TRANSCRIPT_TURNS: usize = 3;
const PART_BYTES: usize = 1024;
/// The lines of the lead's answer that reach the work brief.
const ANSWER_LINES: usize = 15;
const ANSWER_TOKENS: u32 = 1024;
const ADVICE_PROMPT: &str = "A coding milestone keeps failing. Say what is most likely wrong and what to do next, in at most 15 lines of plain text. You cannot run tools.";

/// The four rungs, in the order a milestone climbs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rung {
    Effort,
    Consult,
    Switch,
    Pause,
}

/// What one failed round asks of the run; `Pause` carries what was tried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Raise(Effort),
    Consult,
    Switch(ModelKey),
    Pause(String),
}

/// What failed: the tail of a red check, or the findings a verify left open.
#[derive(Clone, Copy, Debug)]
pub enum Failed<'a> {
    Check(&'a str),
    Verify(&'a [Finding]),
}

/// Where the Switch rung queues the next model for the next checkpoint; `ModelGate` is the real one.
pub trait SwitchQueue {
    fn queue(&self, role: Role, key: &ModelKey) -> Result<(), String>;
}

impl SwitchQueue for ModelGate {
    fn queue(&self, role: Role, key: &ModelKey) -> Result<(), String> {
        self.set_pending(role, key.clone())
    }
}

/// What the ladder reads at one failed round: the failing role, its effort and models, and where a switch is queued.
pub struct Ctx<'a> {
    pub role: Role,
    pub effort: Option<Effort>,
    /// The model the role runs on now.
    pub current: Option<ModelKey>,
    /// The role's models, first to last.
    pub models: &'a [ModelKey],
    pub queue: &'a dyn SwitchQueue,
}

// [SOT:kernel:escalate] `Ladder`, `Rung` and `Action`: the rung each failed round of a milestone reaches.
/// The rungs one milestone has climbed; it starts again when the milestone passes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ladder {
    pub tried: Vec<Rung>,
    /// The effort before the Effort rung raised it, and the level it raised to.
    before: Option<Effort>,
    raised: Option<Effort>,
    switched: Option<String>,
    consult_error: Option<String>,
}

impl Ladder {
    pub fn new() -> Ladder {
        Ladder::default()
    }

    /// The next rung's action for a failed round; the Switch rung queues its model on `cx.queue`. Arithmetic only: no model call.
    pub fn next(&mut self, cx: &Ctx<'_>) -> Action {
        loop {
            match self.tried.last() {
                None => {
                    self.tried.push(Rung::Effort);
                    if let Some(level) = stage_effort::raise(cx.effort) {
                        self.before = cx.effort;
                        self.raised = Some(level);
                        return Action::Raise(level);
                    }
                }
                Some(Rung::Effort) => {
                    self.tried.push(Rung::Consult);
                    return Action::Consult;
                }
                Some(Rung::Consult) => {
                    self.tried.push(Rung::Switch);
                    if let Some(key) = other_model(cx)
                        && cx.queue.queue(cx.role, key).is_ok()
                    {
                        self.switched = Some(key.to_string());
                        return Action::Switch(key.clone());
                    }
                }
                Some(Rung::Switch) => {
                    self.tried.push(Rung::Pause);
                    return Action::Pause(self.summary());
                }
                Some(Rung::Pause) => return Action::Pause(self.summary()),
            }
        }
    }

    /// The milestone passed: the next failure starts at the Effort rung.
    pub fn passed(&mut self) {
        *self = Ladder::default();
    }

    /// The state as the kernel turn facts keep it: `{"escalate": {"rung": .., "milestone": ..}}`.
    pub fn facts(&self, milestone: u32) -> Value {
        json!({"escalate": {
            "rung": self.tried.last().map(|rung| rung_name(*rung)),
            "milestone": milestone,
            "before": self.before.map(Effort::as_str),
            "raised": self.raised.map(Effort::as_str),
            "switched": self.switched,
            "consult_error": self.consult_error,
        }})
    }

    /// The ladder `facts` described; a fresh one when the facts are absent or belong to another milestone.
    pub fn from_facts(facts: &Value, milestone: u32) -> Ladder {
        let state = &facts["escalate"];
        if state["milestone"].as_u64() != Some(u64::from(milestone)) {
            return Ladder::new();
        }
        let rung = state["rung"].as_str();
        let climbed = RUNGS.iter().position(|r| Some(rung_name(*r)) == rung).map_or(0, |at| at + 1);
        Ladder {
            tried: RUNGS[..climbed].to_vec(),
            before: effort_named(&state["before"]),
            raised: effort_named(&state["raised"]),
            switched: state["switched"].as_str().map(str::to_string),
            consult_error: state["consult_error"].as_str().map(str::to_string),
        }
    }

    /// What each rung did, and the question for the user.
    fn summary(&self) -> String {
        let effort = match self.raised {
            Some(level) => format!("raised to {}", level.as_str()),
            None => "already at the highest level".to_string(),
        };
        let consult = match &self.consult_error {
            Some(why) => format!("the lead gave no advice ({why})"),
            None => "asked the lead once".to_string(),
        };
        let switch = match &self.switched {
            Some(key) => format!("queued {key}"),
            None => "no other model to switch to".to_string(),
        };
        format!("the milestone still fails. effort: {effort}; consult: {consult}; model switch: {switch}. How should the run go on?")
    }
}

fn rung_name(rung: Rung) -> &'static str {
    match rung {
        Rung::Effort => "effort",
        Rung::Consult => "consult",
        Rung::Switch => "switch",
        Rung::Pause => "pause",
    }
}

fn effort_named(value: &Value) -> Option<Effort> {
    let name = value.as_str()?;
    [Effort::None, Effort::Low, Effort::Medium, Effort::High].into_iter().find(|level| level.as_str() == name)
}

/// The model after the current one in the role's list, wrapping round; `None` when the list has no other.
fn other_model<'a>(cx: &Ctx<'a>) -> Option<&'a ModelKey> {
    let from = cx.models.iter().position(|m| Some(m) == cx.current.as_ref()).map_or(0, |at| at + 1);
    cx.models.iter().cycle().skip(from).take(cx.models.len()).find(|m| Some(*m) != cx.current.as_ref())
}

/// The last `max` bytes of `text`, cut on a character boundary.
fn tail(text: &str, max: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(max))..]
}

/// The last model turns of the transcript, each with the tool results that answered it.
fn transcript(history: &[Message]) -> String {
    let from = history
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, m)| m.role == teff_provider::Role::Assistant)
        .take(TRANSCRIPT_TURNS)
        .last()
        .map_or(history.len(), |(at, _)| at);
    let mut out = String::new();
    for part in history[from..].iter().flat_map(|m| &m.parts) {
        let line = match part {
            Part::Text(text) => tail(text, PART_BYTES).to_string(),
            Part::ToolCall { name, args, .. } => format!("call {name} {}", tail(&args.to_string(), PART_BYTES)),
            Part::ToolResult { content, .. } => format!("result: {}", tail(content, PART_BYTES)),
            _ => continue,
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// One request to the lead: the plan step, the failing evidence tail and the last turns; at most 15 lines come back.
pub async fn consult(t: &mut Turn<'_>, question: &str) -> Result<String, String> {
    let prompt = format!("{question}\n\nLast turns of the transcript:\n{}", transcript(t.agent().context().history()));
    let models = t.shared().models.clone();
    let rec = Recorder { db: t.db(), session: t.session(), turn: t.number() };
    let answer = utility::complete(models.as_ref(), Role::Orchestrator, ADVICE_PROMPT, &prompt, ANSWER_TOKENS, Some(rec))
        .await
        .map_err(|e| e.to_string())?;
    let lines: Vec<&str> = answer.trim().lines().take(ANSWER_LINES).collect();
    if lines.is_empty() {
        return Err("empty answer".to_string());
    }
    Ok(lines.join("\n"))
}

/// The ladder of `milestone` as the session's latest turn fact left it.
fn load(t: &Turn<'_>, milestone: u32) -> Ladder {
    let stored = t.facts().for_session(t.session()).unwrap_or_default();
    stored
        .iter()
        .rev()
        .filter_map(|row| row.fact.detail.as_ref())
        .find(|detail| detail.get("escalate").is_some())
        .map_or_else(Ladder::new, |detail| Ladder::from_facts(detail, milestone))
}

fn store(t: &Turn<'_>, ladder: &Ladder, milestone: u32) {
    let mut fact = Fact::new(FactKind::Turn);
    fact.detail = Some(ladder.facts(milestone));
    t.facts().record(t.session(), t.number(), fact);
}

/// Puts the implementor's effort back to what it was before the Effort rung.
fn restore_effort(t: &Turn<'_>, ladder: &Ladder) {
    if ladder.raised.is_some() {
        let _ = t.shared().models.set_effort(Role::Implementor, ladder.before);
    }
}

/// Where a switch goes when the session has no model gate: nowhere, so the rung is skipped.
struct NoGate;

impl SwitchQueue for NoGate {
    fn queue(&self, _role: Role, _key: &ModelKey) -> Result<(), String> {
        Err("no model gate in this session".to_string())
    }
}

/// The next rung for the implementor, whose work both a red check and open findings send back.
fn climb(t: &Turn<'_>, ladder: &mut Ladder) -> Action {
    let role = Role::Implementor;
    let shared = t.shared();
    let models: Vec<ModelKey> = shared
        .settings
        .workflow
        .models_for(crate::config::workflow::Role::Implementor)
        .map(|list| list.iter().map(|m| ModelKey { provider: m.provider.clone(), model: m.model.clone() }).collect())
        .unwrap_or_default();
    let gate = t.get::<ModelGate>();
    let queue: &dyn SwitchQueue = match &gate {
        Some(gate) => gate.as_ref(),
        None => &NoGate,
    };
    let (effort, current) = (shared.models.effort(role), shared.models.current(role));
    ladder.next(&Ctx { role, effort, current, models: &models, queue })
}

/// The plan step (the request when the run has no plan) and the tail of what failed.
fn question(cx: &StageCx<'_, '_>, failed: Failed<'_>) -> String {
    let root = &cx.t.shared().root;
    let step = cx
        .st
        .plan_path
        .as_ref()
        .and_then(|path| plan_file::read(&root.join(path)).ok())
        .and_then(|list| list.into_iter().nth(cx.st.milestone as usize))
        .map(|m| format!("{}: {}", m.title, m.goal))
        .unwrap_or_else(|| run_request(root, &cx.st.session));
    let evidence = match failed {
        Failed::Check(text) => text.to_string(),
        Failed::Verify(findings) => findings
            .iter()
            .map(|f| format!("{}:{} {} ({})", f.file, f.line, f.claim, f.evidence))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    format!("Plan step:\n{step}\n\nFailing evidence:\n{}", tail(&evidence, EVIDENCE_BYTES))
}

async fn say(io: &TurnIo, text: String) {
    io.emit(Event::StatusNote { key: "escalate".into(), text }).await;
}

/// A milestone passed: the effort goes back and the next failure starts at the Effort rung.
pub fn on_milestone_passed(cx: &mut StageCx<'_, '_>) {
    let mut ladder = load(cx.t, cx.st.milestone);
    if ladder.tried.is_empty() {
        return;
    }
    restore_effort(cx.t, &ladder);
    ladder.passed();
    store(cx.t, &ladder, cx.st.milestone);
}

/// Called where a round limit pauses the run; `None` keeps that pause, `Some` is what the ladder did instead.
pub async fn on_round_failed(cx: &mut StageCx<'_, '_>, failed: Failed<'_>) -> Option<Action> {
    if cx.t.settings().workflow.kernel.escalate == "off" {
        return None;
    }
    let milestone = cx.st.milestone;
    let mut ladder = load(cx.t, milestone);
    loop {
        let action = climb(cx.t, &mut ladder);
        match &action {
            Action::Raise(level) => {
                let text = match cx.t.shared().models.set_effort(Role::Implementor, Some(*level)) {
                    Ok(()) => format!("effort rung: the next attempt runs at {}", level.as_str()),
                    Err(why) => format!("effort rung: the effort did not change: {why}"),
                };
                say(cx.t.io(), text).await;
            }
            Action::Consult => {
                say(cx.t.io(), "consult rung: asking the lead".to_string()).await;
                let asked = question(cx, failed);
                let turn = cx.t.number();
                let advised = match consult(cx.t, &asked).await {
                    Ok(answer) => cx
                        .t
                        .agent()
                        .push_message(turn, Message::user(format!("advice from the lead:\n{answer}")))
                        .map(|_| ())
                        .map_err(|e| e.to_string()),
                    Err(why) => Err(why),
                };
                if let Err(why) = advised {
                    say(cx.t.io(), format!("consult rung: no advice: {why}")).await;
                    ladder.consult_error = Some(why);
                    store(cx.t, &ladder, milestone);
                    continue;
                }
            }
            Action::Switch(key) => say(cx.t.io(), format!("switch rung: {key} takes over at the next checkpoint")).await,
            Action::Pause(why) => {
                say(cx.t.io(), format!("pause rung: {why}")).await;
                // The ladder starts again after the user answers, so the raised effort ends here.
                restore_effort(cx.t, &ladder);
                ladder.passed();
            }
        }
        store(cx.t, &ladder, milestone);
        return Some(action);
    }
}
