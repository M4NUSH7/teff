//! Extra stages: a command or an agent that runs after a built-in point of the run.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::agents::{self, ReturnShape};
use crate::config::rules::duration_ms;
use crate::config::vars::{Shell, Template, VarSource, VarValue};
use crate::config::{Settings, StageCfg};
use crate::engine::{Turn, wait_cancel};
use crate::git::Git;
use crate::kernel::types::Size;
use crate::protocol::{Event, Role, TextKind};
use crate::subagents::{Manager, SpawnRequest, run_declared_with_timeout};

const POINTS: &str = "plan, work, check, verify";
const FIELDS: &str = "id, after, run, agent, sizes, gate, max_rounds, timeout";
const SIZES: &str = "small, medium, large";
const BUILT_IN: [&str; 5] = ["plan", "work", "check", "verify", "checkpoint"];
const TAIL_LINES: usize = 40;
const TAIL_CHARS: usize = 2000;

/// The built-in points a stage can follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    Plan,
    Work,
    Check,
    Verify,
}

impl Point {
    /// The point named by `text`, if it is one of the four.
    pub fn parse(text: &str) -> Option<Point> {
        [Point::Plan, Point::Work, Point::Check, Point::Verify].into_iter().find(|p| p.as_str() == text)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Point::Plan => "plan",
            Point::Work => "work",
            Point::Check => "check",
            Point::Verify => "verify",
        }
    }
}

/// A checked `[[stage]]` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage {
    pub id: String,
    pub after: Point,
    pub run: Option<String>,
    pub agent: Option<String>,
    pub sizes: Vec<Size>,
    /// `gate = "block"`.
    pub block: bool,
    pub max_rounds: u32,
    pub timeout_ms: u64,
}

/// What the stages of one point amounted to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageOutcome {
    Passed,
    Advised(Vec<String>),
    Blocked { id: String, tail: String },
}

/// One refused field of one entry; `Display` is the message the loader prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageProblem {
    pub index: usize,
    pub key: String,
    pub found: String,
    pub accepted: String,
    message: String,
}

impl std::fmt::Display for StageProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() <= 32
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn shown(value: Option<&toml::Value>) -> String {
    match value {
        None => String::new(),
        Some(toml::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Whether the entry names a `run` or `agent`; an empty text does not.
fn given(value: Option<&toml::Value>) -> bool {
    value.is_some_and(|v| v.as_str().is_none_or(|s| !s.trim().is_empty()))
}

/// The field checks of every entry, in file order.
pub fn validate_entries(entries: &[toml::Table]) -> Vec<StageProblem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let id = entry.get("id").and_then(toml::Value::as_str).unwrap_or("");
        let label = if id.is_empty() { format!("stage #{}", index + 1) } else { format!("stage {id}") };
        let mut refuse = |key: &str, accepted: &str, what: String| {
            out.push(StageProblem {
                index,
                key: key.to_string(),
                found: shown(entry.get(key)),
                accepted: accepted.to_string(),
                message: format!("{label}: {what}"),
            });
        };

        let name_rule = "[a-z][a-z0-9-]{0,31}";
        if id.is_empty() {
            refuse("id", name_rule, format!("needs an id matching {name_rule}"));
        } else if BUILT_IN.contains(&id) {
            refuse("id", name_rule, format!("`{id}` is a built-in stage; pick another id"));
        } else if !valid_id(id) {
            refuse("id", name_rule, format!("id must match {name_rule}"));
        } else if !seen.insert(id.to_string()) {
            refuse("id", name_rule, "the id is used by an earlier stage".to_string());
        }

        if entry.get("after").and_then(toml::Value::as_str).and_then(Point::parse).is_none() {
            let found = shown(entry.get("after"));
            refuse("after", POINTS, format!("after must be one of {POINTS}; found `{found}`"));
        }

        for key in ["run", "agent"] {
            if entry.get(key).is_some_and(|v| !v.is_str()) {
                refuse(key, "text", format!("{key} must be text"));
            }
        }
        if given(entry.get("run")) == given(entry.get("agent")) {
            refuse("run", "exactly one of run or agent", "needs exactly one of run or agent".to_string());
        }

        if let Some(sizes) = entry.get("sizes") {
            let known = |v: &toml::Value| v.as_str().is_some_and(|s| matches!(s, "small" | "medium" | "large"));
            if !sizes.as_array().is_some_and(|a| a.iter().all(known)) {
                refuse("sizes", SIZES, format!("sizes is a list of {SIZES}"));
            }
        }

        if entry.get("gate").is_some_and(|v| !matches!(v.as_str(), Some("block" | "advise"))) {
            refuse("gate", "block, advise", "gate must be block or advise".to_string());
        }

        if entry.get("max_rounds").is_some_and(|v| !v.as_integer().is_some_and(|n| (1..=10).contains(&n))) {
            refuse("max_rounds", "1 to 10", "max_rounds must be 1 to 10".to_string());
        }

        let in_range = |v: &toml::Value| v.as_str().and_then(duration_ms).is_some_and(|ms| (1000..=3_600_000).contains(&ms));
        if entry.get("timeout").is_some_and(|v| !in_range(v)) {
            refuse("timeout", "1s to 1h", "timeout must be a duration from 1s to 1h such as 10m".to_string());
        }

        for key in entry.keys().filter(|k| !FIELDS.split(", ").any(|f| f == k.as_str())) {
            refuse(key, FIELDS, format!("unknown field `{key}`; accepted: {FIELDS}"));
        }
    }
    out
}

fn table_of(cfg: &StageCfg) -> toml::Table {
    toml::Value::try_from(cfg).ok().and_then(|v| v.as_table().cloned()).unwrap_or_default()
}

fn size_of(name: &str) -> Option<Size> {
    match name {
        "small" => Some(Size::Small),
        "medium" => Some(Size::Medium),
        "large" => Some(Size::Large),
        _ => None,
    }
}

/// Why the named agent cannot serve a stage, if it cannot.
fn agent_problem(id: &str, name: &str, block: bool, settings: &Settings) -> Option<String> {
    let entry = match agents::resolve(name, settings) {
        Ok(entry) => entry,
        Err(e) => return Some(format!("stage {id}: agent `{name}`: {e}")),
    };
    if entry.base.sub_role().is_none() {
        return Some(format!("stage {id}: agent `{name}` has base {} and cannot be spawned", entry.base.name()));
    }
    (block && entry.returns != ReturnShape::Verdict).then(|| {
        format!("stage {id}: a blocking agent stage needs an agent that returns a verdict; set gate = \"advise\" or pick a verdict agent")
    })
}

/// The settings' stages, checked, or one message per problem.
pub fn declared(settings: &Settings) -> Result<Vec<Stage>, Vec<String>> {
    let entries: Vec<toml::Table> = settings.workflow.stage.iter().map(table_of).collect();
    let problems = validate_entries(&entries);
    if !problems.is_empty() {
        return Err(problems.iter().map(ToString::to_string).collect());
    }
    let mut stages = Vec::new();
    let mut errors = Vec::new();
    for cfg in &settings.workflow.stage {
        let Some(after) = Point::parse(&cfg.after) else { continue };
        let filled = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
        let (run, agent) = (filled(&cfg.run), filled(&cfg.agent));
        let block = cfg.gate == "block";
        if let Some(name) = &agent {
            errors.extend(agent_problem(&cfg.id, name, block, settings));
        }
        let mut sizes: Vec<Size> = cfg.sizes.iter().filter_map(|s| size_of(s)).collect();
        if sizes.is_empty() {
            sizes = vec![Size::Small, Size::Medium, Size::Large];
        }
        stages.push(Stage { id: cfg.id.clone(), after, run, agent, sizes, block, max_rounds: cfg.max_rounds, timeout_ms: cfg.timeout_ms });
    }
    if errors.is_empty() { Ok(stages) } else { Err(errors) }
}

/// Why one round of a stage did not pass.
struct Failure {
    /// The advisory line's text.
    short: String,
    /// What the writer is told.
    tail: String,
    /// Another round cannot change the answer.
    fatal: bool,
}

impl Failure {
    fn fatal(why: String) -> Failure {
        Failure { short: why.clone(), tail: why, fatal: true }
    }
}

enum Round {
    Passed,
    Note(String),
    Failed(Failure),
}

struct StageVars<'a> {
    root: &'a std::path::Path,
}

impl VarSource for StageVars<'_> {
    fn get(&self, name: &str) -> Option<VarValue> {
        match name {
            "project.root" => Some(VarValue::Str(self.root.display().to_string())),
            "project.name" => Some(VarValue::Str(self.root.file_name()?.to_string_lossy().into_owned())),
            _ => None,
        }
    }
}

/// The `run` text with its variables filled in; `${cfg.checks.*}` are commands, so they are not quoted.
fn render(t: &Turn<'_>, source: &str) -> Result<String, String> {
    if !source.contains("${") {
        return Ok(source.to_string());
    }
    let checks = &t.settings().workflow.checks;
    let mut text = source.to_string();
    for (name, value) in [("typecheck", &checks.typecheck), ("test", &checks.test), ("lint", &checks.lint)] {
        let reference = format!("${{cfg.checks.{name}}}");
        if !source.contains(&reference) {
            continue;
        }
        let Some(command) = value.as_deref().filter(|c| !c.trim().is_empty()) else {
            return Err(format!("check {name} is not configured; next: set checks.{name} or remove it from the stage"));
        };
        text = text.replace(&reference, &command.replace("${", "$${"));
    }
    let shell = if cfg!(windows) { Shell::PowerShell } else { Shell::Posix };
    Template::parse(&text, Default::default())
        .and_then(|template| template.render(&StageVars { root: &t.shared().root }, shell))
        .map_err(|e| e.to_string())
}

/// The last 40 lines of the output, at most 2,000 characters.
fn shaped(output: &str) -> String {
    let output = output.replace("\r\n", "\n");
    let lines: Vec<&str> = output.trim_end().lines().collect();
    let last = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let skip = last.chars().count().saturating_sub(TAIL_CHARS);
    last.chars().skip(skip).collect()
}

/// One run of a `run` stage, through the check stage's runner and its permission check.
async fn command(t: &Turn<'_>, stage: &Stage, source: &str) -> Round {
    let commands = match render(t, source) {
        Ok(command) => [command],
        Err(why) => return Round::Failed(Failure::fatal(why)),
    };
    let skip = HashSet::new();
    let done = run_declared_with_timeout(t, Role::Implementor, &stage.id, &commands, &skip, Duration::from_millis(stage.timeout_ms)).await;
    if let Some(why) = done.refused {
        return Round::Failed(Failure::fatal(why));
    }
    let Some(ran) = done.ran.first().filter(|ran| !ran.run.ok) else {
        return Round::Passed;
    };
    let code = ran.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string());
    let mut tail = shaped(&String::from_utf8_lossy(&ran.blob));
    // With no exit code (timeout, cancel, spawn error) the reason is what the writer needs.
    if ran.exit_code.is_none()
        && let Some(why) = &ran.run.first_error
    {
        tail = format!("{why}\n{tail}");
    }
    Round::Failed(Failure { short: format!("exit {code}"), tail, fatal: false })
}

/// The diff summary an agent stage starts from: the paths changed in the working tree.
async fn changed(t: &Turn<'_>) -> Vec<PathBuf> {
    let root = &t.shared().root;
    let Some(git) = teff_store::project::discover(root).ok().and_then(|project| Git::open(root, &project)) else {
        return Vec::new();
    };
    let paths = git.dirty().await.unwrap_or_default();
    paths.into_iter().filter(|p| !p.starts_with(".teff/")).map(PathBuf::from).collect()
}

fn verdict_text(summary: &str, ret: Option<&Value>) -> String {
    let mut text = summary.to_string();
    let issues = ret.and_then(|r| r.get("issues")).and_then(Value::as_array);
    for issue in issues.into_iter().flatten() {
        let field = |name: &str| issue.get(name).and_then(Value::as_str).unwrap_or("");
        text.push_str(&format!("\n- {} {}: {}", field("severity"), field("location"), field("text")));
    }
    text
}

/// One run of an `agent` stage: the agent at depth 1, judged by the shape of its return.
async fn agent(t: &Turn<'_>, stage: &Stage, name: &str) -> Round {
    let Some(manager) = t.get::<Manager>() else {
        return Round::Failed(Failure::fatal("this session cannot start agents".into()));
    };
    let entry = match agents::resolve(name, t.settings()) {
        Ok(entry) => entry,
        Err(e) => return Round::Failed(Failure::fatal(e.to_string())),
    };
    let Some(role) = entry.base.sub_role() else {
        return Round::Failed(Failure::fatal(format!("agent `{name}` cannot be spawned")));
    };
    let request = SpawnRequest {
        role,
        task: None,
        goal: format!("stage {} after {}: check the work of this milestone", stage.id, stage.after.as_str()),
        context: changed(t).await,
        write_set: Vec::new(),
        checks: Vec::new(),
        commands: Vec::new(),
        agent: Some(name.to_string()),
    };
    let mut pending = manager.submit(manager.cx_of(t), request);
    let mut cancel = t.io().cancel_rx();
    let result = tokio::select! {
        result = pending.wait() => result,
        () = wait_cancel(&mut cancel) => {
            pending.abandon(&manager);
            return Round::Failed(Failure::fatal("cancelled".into()));
        }
    };
    let summary = result.summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let approved = result.ok && result.ret.as_ref().and_then(|r| r.get("approved")).and_then(Value::as_bool) == Some(true);
    match entry.returns {
        ReturnShape::Verdict if approved => Round::Passed,
        ReturnShape::Verdict => {
            let tail = verdict_text(&summary, result.ret.as_ref());
            Round::Failed(Failure { short: summary, tail, fatal: false })
        }
        _ => Round::Note(summary),
    }
}

/// Sends a failing tail back to the session's writer.
async fn fix(t: &mut Turn<'_>, stage: &Stage, round: u32, tail: &str) {
    let prompt = format!("stage {} failed (round {round} of {}); fix the cause:\n{tail}", stage.id, stage.max_rounds);
    let (writer, io) = t.split();
    // A writer that fails changes nothing, and the next round reports the stage again.
    let _ = writer.run(prompt, io).await;
}

async fn note(t: &Turn<'_>, advised: &mut Vec<String>, line: String) {
    t.io().emit(Event::Text { kind: TextKind::Finding, text: line.clone(), done: true }).await;
    advised.push(line);
}

// [SOT:workflow:stage] Runs, in file order, the stages that follow `point` and apply to `size`.
pub async fn run_at(t: &mut Turn<'_>, point: Point, size: Size) -> StageOutcome {
    let stages = match declared(t.settings()) {
        Ok(stages) => stages,
        Err(errors) => return StageOutcome::Blocked { id: "stages".into(), tail: errors.join("\n") },
    };
    let mut advised = Vec::new();
    for stage in stages.iter().filter(|s| s.after == point && s.sizes.contains(&size)) {
        let mut round = 1;
        loop {
            let done = match (&stage.run, &stage.agent) {
                (Some(source), _) => command(t, stage, source).await,
                (None, Some(name)) => agent(t, stage, name).await,
                (None, None) => Round::Passed,
            };
            let failure = match done {
                Round::Passed => break,
                Round::Note(text) => {
                    note(t, &mut advised, format!("stage {}: {text}", stage.id)).await;
                    break;
                }
                Round::Failed(failure) => failure,
            };
            if t.cancelled() {
                return StageOutcome::Blocked { id: stage.id.clone(), tail: "cancelled".into() };
            }
            if !stage.block {
                note(t, &mut advised, format!("stage {}: {}", stage.id, failure.short)).await;
                break;
            }
            if failure.fatal || round >= stage.max_rounds {
                let tail = format!("stage {} failed after {round} rounds\n{}", stage.id, failure.tail);
                return StageOutcome::Blocked { id: stage.id.clone(), tail };
            }
            fix(t, stage, round, &failure.tail).await;
            if t.cancelled() {
                return StageOutcome::Blocked { id: stage.id.clone(), tail: "cancelled".into() };
            }
            round += 1;
        }
    }
    if advised.is_empty() { StageOutcome::Passed } else { StageOutcome::Advised(advised) }
}
