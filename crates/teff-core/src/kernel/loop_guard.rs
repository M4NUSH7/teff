//! Loop detection: the same call again and again, or turns that change nothing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};
use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::protocol::{Decoded, Kind, Question};
use teff_provider::{ChatRequest, Message, Part, Role as MsgRole};

use crate::agent::Agent;
use crate::engine::{Shared, Turn, TurnIo};
use crate::facts::{Fact, FactKind};
use crate::gate::GateBridge;
use crate::memory::registry::{self, Known, Seen};
use crate::protocol::{CallId, Event, SessionId};

use super::plan_file;
use super::types::KernelState;

const QUESTION: &str = "Is this step done, or is the loop still making progress?";
const CARD_TOKENS: usize = 800;
const PROMPT_CHARS: usize = 200;
const ERROR_REPEAT: u32 = 3;
const ERROR_STOP: u32 = 5;
const ERROR_REPEAT_TEXT: &str = "REPEAT: this error came back 3 times. Do not run it again as it is. State the cause, then change something else.";

/// A loop the guard noticed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopKind {
    Repeat { tool: String, count: u32 },
    Idle { turns: u32 },
}

/// What the kernel does about a loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopAction {
    EndTurn,
    Drop(String),
    Remind(String),
}

/// What the agent loop does after a tool batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopStep {
    Continue,
    EndTurn(String),
    Remind(String),
}

/// One call of a tool batch.
#[derive(Clone, Debug)]
pub struct BatchCall {
    pub id: CallId,
    pub tool: String,
    pub args: Value,
}

// [SOT:kernel:loop-wiring] Feeds a batch and its results to the guard; the first loop it reports is judged and acted on.
pub async fn after_batch(agent: &mut Agent, io: &TurnIo, turn: u32, calls: &[BatchCall], results: &[Part]) -> LoopStep {
    let Some(mut guard) = agent.loop_guard_mut().take() else {
        return LoopStep::Continue;
    };
    let shared = Arc::clone(agent.shared());
    let known = guard.watch_errors(&shared, agent.session(), turn, calls, results);
    let mut repeat = None;
    for call in calls {
        let seen = guard.observe_call(&call.tool, &call.args);
        repeat = repeat.or(seen);
    }
    let new_result = guard.observe_results(results);
    let idle = guard.observe_turn(false, new_result);
    let Some(kind) = repeat.or(idle) else {
        *agent.loop_guard_mut() = Some(guard);
        return known;
    };
    let step = step_text(agent, &shared);
    let action = decide(&Turn::new(turn, agent, io, &shared), &kind, &step).await;
    guard.act(action.clone());
    *agent.loop_guard_mut() = Some(guard);
    match action {
        LoopAction::EndTurn => LoopStep::EndTurn(format!("stopped: {}", note(&kind, &LoopAction::EndTurn))),
        LoopAction::Remind(text) => LoopStep::Remind(text),
        LoopAction::Drop(_) => LoopStep::Continue,
    }
}

fn rank(step: &LoopStep) -> u8 {
    match step {
        LoopStep::Continue => 0,
        LoopStep::Remind(_) => 1,
        LoopStep::EndTurn(_) => 2,
    }
}

/// The same command head as a later pass is matched on: two words of a command, a path, else the tool.
fn call_head(call: &BatchCall) -> String {
    if let Some(command) = call.args.get("command").and_then(Value::as_str) {
        return command.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    }
    call.args.get("path").and_then(Value::as_str).map_or_else(|| call.tool.clone(), str::to_string)
}

/// The tool facts of the session that name files, in order.
fn touched_facts(shared: &Shared, session: &SessionId) -> Vec<crate::facts::StoredFact> {
    let all = shared.facts.for_session(session).unwrap_or_else(|e| {
        registry::warn(&e);
        Vec::new()
    });
    all.into_iter().filter(|f| f.fact.kind == FactKind::Tool && !f.fact.paths.is_empty()).collect()
}

/// The files the tool facts after the first `mark` of them name, each once, relative to the project root.
fn changed_since(shared: &Shared, session: &SessionId, mark: usize) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for fact in touched_facts(shared, session).into_iter().skip(mark) {
        for path in fact.fact.paths {
            let shown = std::path::Path::new(&path).strip_prefix(&shared.root).map_or(path.clone(), |p| p.display().to_string());
            let shown = shown.replace('\\', "/");
            if !files.contains(&shown) {
                files.push(shown);
            }
        }
    }
    files
}

/// The first open milestone of the kernel plan, else the start of the last user prompt.
fn step_text(agent: &Agent, shared: &Shared) -> String {
    open_step(shared, &agent.session().0).unwrap_or_else(|| prompt_head(agent.context().history()))
}

fn open_step(shared: &Shared, session: &str) -> Option<String> {
    let path = KernelState::load(&shared.db, session).ok()??.plan_path?;
    let text = std::fs::read_to_string(shared.root.join(path)).ok()?;
    plan_file::parse(&text).ok()?.into_iter().find(|m| !m.done).map(|m| m.title)
}

fn prompt_head(history: &[Message]) -> String {
    history
        .iter()
        .rev()
        .filter(|m| matches!(m.role, MsgRole::User))
        .map(|m| m.parts.iter().filter_map(|p| match p { Part::Text(t) => Some(t.as_str()), _ => None }).collect::<String>())
        .find(|text| !text.is_empty() && text != crate::output::CONTINUE_TEXT)
        .unwrap_or_default()
        .chars()
        .take(PROMPT_CHARS)
        .collect()
}

// [SOT:kernel:loop-guard] Counts repeated calls and idle turns; one action resets both counters.
#[derive(Debug)]
pub struct LoopGuard {
    pub repeat: u32,
    pub idle_turns: u32,
    calls: HashMap<String, u32>,
    idle: u32,
    pending_drop: Option<String>,
    results: HashSet<String>,
    errors: ErrorWatch,
}

/// What the guard knows of this session's failures: hits per registry key, keys reminded, failed calls awaiting a pass.
#[derive(Debug, Default)]
struct ErrorWatch {
    hits: HashMap<String, u32>,
    reminded: HashSet<String>,
    failed: HashMap<(String, String), usize>,
}

impl LoopGuard {
    pub fn new(repeat: u32, idle_turns: u32) -> LoopGuard {
        LoopGuard {
            repeat,
            idle_turns,
            calls: HashMap::new(),
            idle: 0,
            pending_drop: None,
            results: HashSet::new(),
            errors: ErrorWatch::default(),
        }
    }

    /// Feeds each failed result to the registry and each pass to its fix; the strongest step the registry asks for.
    fn watch_errors(&mut self, shared: &Shared, session: &SessionId, turn: u32, calls: &[BatchCall], results: &[Part]) -> LoopStep {
        let mut step = LoopStep::Continue;
        for part in results {
            let Part::ToolResult { id, content, is_error } = part else { continue };
            let Some(call) = calls.iter().find(|c| c.id.0 == *id) else { continue };
            let head = call_head(call);
            if !*is_error {
                if let Some(mark) = self.errors.failed.remove(&(call.tool.clone(), head.clone())) {
                    let files = changed_since(shared, session, mark);
                    registry::resolve(&shared.db, &session.0, &call.tool, &head, &files);
                }
                continue;
            }
            if content.trim().is_empty() || content.starts_with("denied:") || content.starts_with("not run:") {
                continue;
            }
            let seen = Seen { session: session.0.clone(), turn, tool: call.tool.clone(), error: content.clone(), root: shared.root.clone() };
            let known = registry::observe(&shared.db, &seen);
            if known.key.is_empty() {
                continue;
            }
            self.errors.failed.insert((call.tool.clone(), head), touched_facts(shared, session).len());
            let hits = {
                let n = self.errors.hits.entry(known.key.clone()).or_insert(0);
                *n += 1;
                *n
            };
            let next = self.error_step(&known, hits);
            if rank(&next) > rank(&step) {
                step = next;
            }
        }
        step
    }

    /// The stop at the fifth hit, the stop text at the third with no fix on record, else the fix once per session.
    fn error_step(&mut self, known: &Known, hits: u32) -> LoopStep {
        if hits >= ERROR_STOP {
            return LoopStep::EndTurn(format!("stopped: the same error {ERROR_STOP} times"));
        }
        if hits == ERROR_REPEAT && known.fix.is_none() {
            return LoopStep::Remind(ERROR_REPEAT_TEXT.to_string());
        }
        match registry::reminder(known) {
            Some(text) if self.errors.reminded.insert(known.key.clone()) => LoopStep::Remind(text),
            _ => LoopStep::Continue,
        }
    }

    /// Whether a result has content not seen before; every result of the batch is remembered.
    fn observe_results(&mut self, results: &[Part]) -> bool {
        let mut new = false;
        for part in results {
            if let Part::ToolResult { content, .. } = part {
                new |= self.results.insert(crate::sha::sha256_hex(content.as_bytes()));
            }
        }
        new
    }

    /// `Some(Repeat)` when the same tool and arguments were seen `repeat` times in a row.
    pub fn observe_call(&mut self, tool: &str, args: &Value) -> Option<LoopKind> {
        let key = format!("{tool}|{}", crate::sha::sha256_hex(canonical(args).as_bytes()));
        let limit = self.repeat;
        let count = {
            let seen = self.calls.entry(key).or_insert(0);
            *seen += 1;
            *seen
        };
        (count >= limit).then(|| LoopKind::Repeat { tool: tool.into(), count })
    }

    /// `Some(Idle)` when `idle_turns` turns in a row changed no file and brought no new result.
    pub fn observe_turn(&mut self, changed_files: bool, new_result: bool) -> Option<LoopKind> {
        if changed_files || new_result {
            self.idle = 0;
            return None;
        }
        self.idle += 1;
        (self.idle >= self.idle_turns).then_some(LoopKind::Idle { turns: self.idle })
    }

    /// Records the action taken for a loop: both counters start again and a `Drop` waits for the next request.
    pub fn act(&mut self, action: LoopAction) {
        self.calls.clear();
        self.idle = 0;
        self.pending_drop = match action {
            LoopAction::Drop(tool) => Some(tool),
            LoopAction::EndTurn | LoopAction::Remind(_) => None,
        };
    }

    /// Removes the tool a pending `Drop` names from `req`, once.
    pub fn shape_request(&mut self, req: &mut ChatRequest) {
        if let Some(tool) = self.pending_drop.take() {
            req.tools.retain(|t| t.name != tool);
        }
    }
}

/// Asks the decision model whether the step is done and maps the answer to an action.
pub async fn decide(t: &Turn<'_>, kind: &LoopKind, step_text: &str) -> LoopAction {
    let action = match verdict(t, kind, step_text).await {
        Some(true) => LoopAction::EndTurn,
        _ => next(kind, step_text),
    };
    let _ = t.io().emit(Event::StatusNote { key: "loop".into(), text: note(kind, &action) }).await;
    let mut fact = Fact::new(FactKind::Turn);
    fact.detail = Some(json!({ "loop": { "kind": kind_name(kind), "action": action_name(&action) } }));
    t.facts().record(t.session(), t.number(), fact);
    action
}

/// The judge's answer; no asker, or an answer that is not a yes or no, is unknown.
async fn verdict(t: &Turn<'_>, kind: &LoopKind, step_text: &str) -> Option<bool> {
    let asker = match t.get::<Asker>() {
        Some(asker) => asker,
        None => Arc::clone(t.get::<GateBridge>()?.asker()),
    };
    if !asker.available() {
        return None;
    }
    let mut b = CardBuilder::new(asker.counter(), CARD_TOKENS);
    b.field("step", &one_line(step_text), 3).field("calls", &summaries(kind), 2);
    let card = b.build();
    let answers = tokio::task::spawn_blocking(move || asker.ask(Use::StepDone, &card, &[question()])).await.ok()?;
    match answers.first().map(|a| &a.decoded) {
        Some(Decoded::Noul(yes)) => Some(*yes),
        _ => None,
    }
}

fn question() -> Question {
    Question { kind: Kind::Noul, text: QUESTION.into(), options: Vec::new() }
}

/// What the guard does when the step is not done; it never only refuses.
fn next(kind: &LoopKind, step_text: &str) -> LoopAction {
    match kind {
        LoopKind::Repeat { tool, .. } => LoopAction::Drop(tool.clone()),
        LoopKind::Idle { turns } => LoopAction::Remind(reminder(step_text, *turns)),
    }
}

fn reminder(step_text: &str, turns: u32) -> String {
    let step = one_line(step_text);
    let step = if step.is_empty() { "the current plan step".to_string() } else { step };
    format!("step \"{step}\": {turns} turns changed no file and brought no new tool result; finish it or report what blocks it")
}

fn note(kind: &LoopKind, action: &LoopAction) -> String {
    match (kind, action) {
        (LoopKind::Repeat { tool, count }, LoopAction::EndTurn) => {
            format!("{tool} repeated {count} times: the step is done, ending the turn")
        }
        (LoopKind::Repeat { tool, count }, _) => format!("{tool} repeated {count} times: left out of the next request"),
        (LoopKind::Idle { turns }, LoopAction::EndTurn) => {
            format!("{turns} turns changed nothing: the step is done, ending the turn")
        }
        (LoopKind::Idle { turns }, _) => format!("{turns} turns changed nothing: reminded of the step"),
    }
}

/// The last three calls of the loop, one line each.
fn summaries(kind: &LoopKind) -> String {
    match kind {
        LoopKind::Repeat { tool, count } => ((*count).saturating_sub(2).max(1)..=*count)
            .map(|n| format!("{tool}: the same call, {n} of {count}"))
            .collect::<Vec<_>>()
            .join("\n"),
        LoopKind::Idle { turns } => ((*turns).saturating_sub(2).max(1)..=*turns)
            .map(|n| format!("turn {n} of {turns}: no file change, no new tool result"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn kind_name(kind: &LoopKind) -> &'static str {
    match kind {
        LoopKind::Repeat { .. } => "repeat",
        LoopKind::Idle { .. } => "idle",
    }
}

fn action_name(action: &LoopAction) -> &'static str {
    match action {
        LoopAction::EndTurn => "end_turn",
        LoopAction::Drop(_) => "drop",
        LoopAction::Remind(_) => "remind",
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// JSON with object keys sorted, so argument order does not change the hash.
fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                if let Some(value) = map.get(k.as_str()) {
                    write_canonical(value, out);
                }
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}
