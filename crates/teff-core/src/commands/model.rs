//! `/model [role] [provider/model]`: opens the models screen (`models_screen`), or applies a
//! typed session-only pick; `/model list` prints every role in text.

use futures_util::future::BoxFuture;
use teff_provider::Effort;
use teff_provider::fallback::ModelKey;

use std::path::PathBuf;

use super::agent_config::{role_rows, rows as role_menu_rows};
use super::menu::{complain, menu_row, say, say_sections};
use super::models_screen::{DECISION, MAIN, Screen, row_for};
use super::registry::{Command, CommandSpec};
use crate::config::{self, Target, TeffHome};
use crate::engine::CommandCx;
use crate::models::ModelChoice;
use crate::protocol::{MenuAct, MenuRow, Role};

pub(crate) const ROLES: [(&str, Role); 5] = [
    ("orchestrator", Role::Orchestrator),
    ("implementor", Role::Implementor),
    ("worker", Role::Worker),
    ("reviewer", Role::Reviewer),
    ("utility", Role::Utility),
];

/// The pseudo-role every role inherits from: `workflow.roles.default`.
pub(crate) const DEFAULT_ROLE: &str = "default";

const USAGE: &str =
    "/model [provider/model] | /model [main | orchestrator | implementor | worker | reviewer | utility | decision | list] [provider/model | -]";

/// `/model list`: every role's model in text, for terminals without menus.
const LIST: &str = "list";

pub struct ModelCommand {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    screen: Screen,
}

impl ModelCommand {
    pub fn new(home: TeffHome, launch: PathBuf) -> Self {
        let mut args: Vec<&str> = ROLES.iter().map(|(name, _)| *name).collect();
        args.push(DEFAULT_ROLE);
        ModelCommand {
            spec: CommandSpec::new("model", "Pick a role's model, for this session or saved", USAGE)
                .with_args(&args),
            screen: Screen::new(home.clone(), launch.clone()),
            home,
            launch,
        }
    }

    /// Two sections: what each role uses now (session overrides included) and what the files
    /// set, with inheritance.
    async fn list(&self, cx: &mut CommandCx<'_>) {
        let mut now: Vec<String> = ROLES
            .iter()
            .map(|(name, role)| {
                let model = cx.models().current(*role).map_or_else(|| "none".to_string(), |k| k.to_string());
                match cx.models().effort(*role) {
                    Some(e) => format!("{name}  {model}  effort {}", e.as_str()),
                    None => format!("{name}  {model}"),
                }
            })
            .collect();
        now.extend(self.screen.decision_line(cx));
        let configured = match role_rows(&self.home, cx, &self.launch) {
            Ok(roles) => role_menu_rows(&roles, cx.root())
                .into_iter()
                .map(|r| r.cells.join("  "))
                .collect(),
            Err(e) => return complain(cx, &format!("cannot read the workflow files: {e}")),
        };
        let groups = [("this session".to_string(), now), ("configured".to_string(), configured)];
        say_sections(cx, &groups).await;
    }
}

pub(crate) fn parse_role(text: &str) -> Option<Role> {
    ROLES.iter().find(|(name, _)| *name == text).map(|(_, r)| *r)
}

/// `provider/model`, where the model may itself contain slashes.
pub(crate) fn parse_key(text: &str) -> Option<ModelKey> {
    let (provider, model) = text.split_once('/')?;
    (!provider.is_empty() && !model.is_empty()).then(|| ModelKey {
        provider: provider.into(),
        model: model.into(),
    })
}

/// The effort as a menu cell. A role without one runs at the provider's medium.
fn effort_cell(effort: Option<Effort>) -> &'static str {
    match effort.unwrap_or(Effort::Medium) {
        Effort::Low => "low",
        Effort::Medium => "med",
        Effort::High => "high",
        Effort::None => "none",
    }
}

/// `f`: low, medium, high, low.
pub(super) fn next_effort(effort: Option<Effort>) -> Effort {
    match effort.unwrap_or(Effort::Medium) {
        Effort::Low => Effort::Medium,
        Effort::Medium => Effort::High,
        Effort::High => Effort::Low,
        Effort::None => Effort::Low,
    }
}

fn context_cell(tokens: u64) -> String {
    match tokens {
        0 => "-".into(),
        t if t >= 1_000_000 && t % 1_000_000 == 0 => format!("{}M", t / 1_000_000),
        t if t >= 1_000 => format!("{}k", t / 1_000),
        t => t.to_string(),
    }
}

fn price_cell(c: &ModelChoice) -> String {
    match &c.price {
        None => "-".into(),
        Some(p) if p.input == 0.0 && p.output == 0.0 => "free".into(),
        Some(p) => format!("${}/${}", p.input, p.output),
    }
}

/// The columns of every model picker.
pub(crate) fn choice_columns() -> Vec<String> {
    ["model", "variant", "ctx", "tools", "img", "effort", "price"]
        .into_iter()
        .map(String::from)
        .collect()
}

/// One row per choice, keyed `provider/model`; models of providers without a key are dim.
/// `effort` is the effort a reasoning model would run at.
pub(crate) fn choice_rows(choices: &[ModelChoice], effort: Option<Effort>) -> Vec<MenuRow> {
    choices
        .iter()
        .map(|c| {
            let key = c.key.to_string();
            let mut row = menu_row(
                &key,
                vec![
                    key.clone(),
                    c.variant.clone().unwrap_or_else(|| "-".into()),
                    context_cell(c.context),
                    if c.tools { "yes" } else { "no" }.into(),
                    if c.image_input { "yes" } else { "-" }.into(),
                    if c.reasoning { effort_cell(effort) } else { "-" }.into(),
                    price_cell(c),
                ],
            );
            row.dim = !c.has_key;
            row
        })
        .collect()
}

/// The first model of `workflow.roles.<role>` as the files hold it now.
#[allow(dead_code)] // frozen signature (PHASE.md); the screen reads the files itself
pub(crate) fn saved_model(home: &TeffHome, cx: &CommandCx<'_>, role: &str) -> Option<String> {
    let settings = config::load(home, cx.project(), cx.library()).ok()?;
    let key = format!("workflow.roles.{role}");
    config::leaves(&settings, &config::Sources::default())
        .into_iter()
        .find(|l| l.key == key)
        .and_then(|l| l.value.as_array()?.first()?.as_str().map(String::from))
}

/// Writes `[key]` as `workflow.roles.<role>` in the chosen file.
pub(crate) fn write_role(
    home: &TeffHome,
    cx: &CommandCx<'_>,
    role: &str,
    key: Option<&ModelKey>,
    target: Target,
) -> Result<std::path::PathBuf, String> {
    let list: Vec<String> = key.into_iter().map(ToString::to_string).collect();
    let value = serde_json::to_string(&list).expect("a list of strings serialises");
    config::set(home, cx.project(), &format!("workflow.roles.{role}"), &value, target)
        .map_err(|e| e.to_string())
}

impl Command for ModelCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let words: Vec<&str> = args.split_whitespace().collect();
            match words.as_slice() {
                [] => self.screen.open(cx, None),
                [LIST] => self.list(cx).await,
                [role] => match row_for(role) {
                    Some(row) => self.screen.open(cx, Some(row)),
                    None => match parse_key(role) {
                        Some(key) => self.screen.pick_lead(cx, key),
                        None => complain(cx, &format!("unknown role `{role}`; usage: {USAGE}")),
                    },
                },
                [role, _] if row_for(role) == Some(MAIN) => complain(
                    cx,
                    "the Main model has no typed session pick; /model main, then Enter saves it or s applies it to this session",
                ),
                [role, _] if row_for(role) == Some(DECISION) => {
                    complain(cx, "the Decision row has no model to pick; /model decision opens its settings");
                }
                [role, what] => {
                    let Some(row) = parse_role(role).and_then(|_| row_for(role)) else {
                        return complain(cx, &format!("unknown role `{role}`; usage: {USAGE}"));
                    };
                    let key = if *what == "-" {
                        None
                    } else {
                        match parse_key(what) {
                            Some(k) => Some(k),
                            None => return complain(cx, &format!("`{what}` is not provider/model")),
                        }
                    };
                    match self.screen.apply_session(cx, row, key) {
                        Ok(sentence) => say(cx, &sentence),
                        Err(e) => complain(cx, &e),
                    }
                }
                _ => complain(cx, &format!("usage: {USAGE}")),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.screen.on_menu(act, cx).await })
    }
}
