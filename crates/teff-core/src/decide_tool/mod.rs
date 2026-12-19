//! The `decide` tool: the main model asks the decision model by naming an open template and its variables.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_gate::ask::Asker;
use teff_store::Db;

use crate::config::Settings;
use crate::engine::EngineBuilder;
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

/// One call: checked, rendered from the registry, asked, recorded, answered in one line.
pub async fn handle(decide: &Decide, input: Value, cx: &ToolCx) -> ToolOutput {
    let _ = (&decide.db, &decide.root, input, cx);
    unimplemented!("54-31: the decide handler")
}
