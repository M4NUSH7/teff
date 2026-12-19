//! The `decide` tool: the main model asks the decision model by naming an open template and its variables.

mod vars;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Decoded, Kind};
use teff_gate::templates::{self, TemplateId};
use teff_store::{Db, now_ms};

use crate::config::Settings;
use crate::engine::EngineBuilder;
use crate::judge_record::ASKED_BY_MODEL;
use crate::links::{self, Link, Origin, Relation};
use crate::session::Prepared;
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};

/// The tool's name.
pub const NAME: &str = "decide";

/// The same bytes in every session: one line per open template with its variable names.
pub const DESCRIPTION: &str = "Ask the decision model by filling a template. You give ids of records, never a question.\n\
    DecideCheck: claim, records. Do the records support the claim?\n\
    DecideChoice: goal, options (2 to 4), records. Which option fits the goal best?";

/// The template ids of `templates::open_to_model()`, as the schema lists them.
pub const TEMPLATES: [&str; 2] = ["DecideCheck", "DecideChoice"];

/// The input schema: no field takes a question.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "template": {"type": "string", "enum": TEMPLATES},
            "vars": {
                "type": "object",
                "description": "exactly the variables of the template; records is 1 to 6 ids",
                "additionalProperties": true
            }
        },
        "required": ["template", "vars"],
        "additionalProperties": false
    })
}

/// Whether a session offers the tool: a source answers and the turn's cap is above 0.
pub fn offered(asker: &Asker, settings: &Settings) -> bool {
    settings.config.judge.decide_per_turn > 0 && asker.has_model_tier()
}

/// What one call reads: the source, the store the record ids resolve in, and the settings.
pub struct Decide {
    pub asker: Arc<Asker>,
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub settings: Arc<Settings>,
}

/// Gives `decide` to the session's agent.
pub struct DecideTools {
    tool: Arc<DecideTool>,
}

impl DecideTools {
    pub fn new(decide: Decide) -> Self {
        let def = ToolDef { name: NAME.into(), description: DESCRIPTION.into(), schema: schema(), read_only: true };
        Self { tool: Arc::new(DecideTool { def, decide }) }
    }
}

impl ToolProvider for DecideTools {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth > 0 {
            return Vec::new();
        }
        vec![self.tool.clone()]
    }
}

/// The wiring line.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let (Some(db), Some(asker)) = (b.db().cloned(), b.get::<Asker>()) else {
        return;
    };
    if !offered(&asker, &p.settings) {
        return;
    }
    let settings = Arc::new(p.settings.clone());
    b.tools(Arc::new(DecideTools::new(Decide { asker, db, root: p.project.root.clone(), settings })));
}

struct DecideTool {
    def: ToolDef,
    decide: Decide,
}

impl Tool for DecideTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        input.get("template").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        Ok(vec![Action::new(ActionKind::Read, format!("{NAME} {}", self.target(input)))])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(handle(&self.decide, input, cx))
    }
}

type TurnKey = (usize, String, u32);

static CALLS: Mutex<BTreeMap<TurnKey, u32>> = Mutex::new(BTreeMap::new());

/// One ask at a time, so an answer row written during a call belongs to that call.
static ASKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// [SOT:judge:decide-tool] One call: checked, rendered from the registry, asked, recorded, answered in one line.
pub async fn handle(decide: &Decide, input: Value, cx: &ToolCx) -> ToolOutput {
    match run(decide, input, cx).await {
        Ok(text) => ToolOutput::ok(one_line(&text)),
        Err(reason) => ToolOutput::failed(one_line(&reason)),
    }
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

async fn run(decide: &Decide, input: Value, cx: &ToolCx) -> Result<String, String> {
    if !decide.asker.has_model_tier() {
        return Err("no decision source is configured".into());
    }
    let cap = decide.settings.config.judge.decide_per_turn;
    if calls_in_turn(decide, cx) >= cap {
        return Err(format!("decide is limited to {cap} calls per turn"));
    }
    let prepared = vars::prepare(&input, decide.asker.counter(), &decide.db, &decide.root)?;
    let rendered = templates::render(prepared.template, &prepared.vars);
    count_call(decide, cx);
    let _asking = ASKING.lock().await;
    let before = last_answer_row(decide);
    let asker = decide.asker.clone();
    let (card, questions) = (rendered.card.clone(), rendered.questions.clone());
    let answers = tokio::task::spawn_blocking(move || asker.ask(Use::Decide, &card, &questions))
        .await
        .unwrap_or_default();
    let Some(answer) = answers.into_iter().next() else {
        return Ok("no decision: no answer".into());
    };
    let answered = !answer.probabilities.is_empty();
    if answered && let Some(before) = before {
        record(decide, cx, prepared.template, &prepared.records, before);
    }
    Ok(answer_line(decide, &rendered, &answer, answered))
}

fn turn_key(decide: &Decide, cx: &ToolCx) -> TurnKey {
    (Arc::as_ptr(&decide.db) as usize, cx.session.0.clone(), cx.turn)
}

fn calls_in_turn(decide: &Decide, cx: &ToolCx) -> u32 {
    CALLS.lock().unwrap_or_else(|p| p.into_inner()).get(&turn_key(decide, cx)).copied().unwrap_or(0)
}

fn count_call(decide: &Decide, cx: &ToolCx) {
    *CALLS.lock().unwrap_or_else(|p| p.into_inner()).entry(turn_key(decide, cx)).or_insert(0) += 1;
}

fn answer_line(decide: &Decide, rendered: &templates::Rendered, answer: &Answer, answered: bool) -> String {
    if !answered {
        return "no decision: source did not answer".into();
    }
    let question = rendered.questions.first();
    let option = match answer.decoded {
        Decoded::Noul(b) => if b { "yes".to_string() } else { "no".to_string() },
        Decoded::Choice(i) | Decoded::Score(i) => {
            question.and_then(|q| q.options.get(i)).cloned().unwrap_or_else(|| format!("option {i}"))
        }
        Decoded::Unknown => match question.map(|q| q.kind) {
            Some(Kind::Noul) if answer.probabilities.len() == 1 => {
                if answer.probabilities[0] >= 0.5 { "yes".to_string() } else { "no".to_string() }
            }
            Some(Kind::Choice | Kind::Score) if !answer.probabilities.is_empty() => {
                let best = teff_gate::protocol::arg_max(&answer.probabilities);
                question.and_then(|q| q.options.get(best)).cloned().unwrap_or_else(|| format!("option {best}"))
            }
            _ => "unknown".to_string(),
        },
    };
    format!("decided: {option} | {} | {}", certainty(decide, question, answer), source_name(decide, answer))
}

fn certainty(decide: &Decide, question: Option<&teff_gate::protocol::Question>, answer: &Answer) -> &'static str {
    let judge = &decide.settings.config.judge;
    let ((low, high), _) = crate::judge_remote::unsure_band(judge.unsure_low, judge.unsure_high);
    let p = match question.map(|q| q.kind) {
        Some(Kind::Noul) => answer.probabilities.first().copied().unwrap_or(0.5),
        _ => answer.probabilities.iter().copied().fold(0.0_f32, f32::max),
    };
    if low < high && p > low && p < high { "unsure" } else { "sure" }
}

fn source_name(decide: &Decide, answer: &Answer) -> String {
    let name = decide
        .asker
        .judge_status()
        .remote
        .map(|(provider, _)| provider)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| answer.checkpoint.clone());
    if name.trim().is_empty() { "decision source".into() } else { name }
}

/// The newest answer row, 0 for none; `None` when the store cannot be read.
fn last_answer_row(decide: &Decide) -> Option<i64> {
    decide.db.flush().ok()?;
    decide.db.read(|c| Ok(c.query_row("SELECT COALESCE(MAX(rowid), 0) FROM judge_answers", [], |r| r.get(0))?)).ok()
}

// The stored card may be redacted, so the row is found as the one written since `before`, not by its card hash.
fn record(decide: &Decide, cx: &ToolCx, template: TemplateId, records: &[String], before: i64) {
    if decide.db.flush().is_err() {
        return;
    }
    let session = cx.session.0.clone();
    let found = decide
        .db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT id FROM judge_answers WHERE session_id = ?1 AND use_no = ?2 AND rowid > ?3 ORDER BY rowid DESC LIMIT 1",
                rusqlite::params![session, Use::Decide as i32, before],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .ok()
        .flatten();
    let Some(id) = found else { return };
    let template = format!("{template:?}");
    let records = serde_json::to_string(records).unwrap_or_default();
    let turn = format!("turn:{}:{}", cx.session.0, cx.turn);
    let at = now_ms();
    let _ = decide.db.write(move |tx| {
        tx.execute(
            "UPDATE judge_answers SET origin = ?1, template = ?2, records = ?3 WHERE id = ?4",
            rusqlite::params![ASKED_BY_MODEL, template, records, id],
        )?;
        links::add(
            tx,
            &Link {
                from: id.clone(),
                rel: Relation::MadeBy,
                to: turn,
                origin: Origin::Recorded,
                evidence: Vec::new(),
                at,
            },
        )?;
        Ok(())
    });
}
