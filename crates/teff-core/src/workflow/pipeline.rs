//! The planned turn: needs-a-plan question, plan, gate bands, routing, run, review, outcomes.

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_gate::ask::Use;
use teff_gate::checks::{command_parts, git_word};
use teff_gate::plan::{Plan, TaskPlan, inside};
use teff_gate::{Attempt, Behaviour, GateResult, GateVerdict};
use teff_gate::protocol::{Decoded, Kind, Question};

use super::difficulty::{DifficultyCx, confidence, judge_difficulty, static_difficulty};
use super::stages::{Point, StageOutcome, run_at};
use super::waves::run::{WaveEnv, WaveGitOps, WaveOpts, run_waves};
use super::waves::turn::TurnExec;
use super::waves::view::WaveBoard;
use super::waves::{plan_waves, qualifies};
use super::store::{self, Row};
use crate::config;
use super::{DefaultRunner, DirectTurns, RoutedTask, TaskReport, TaskRunner, UnderstandingSlot, WorkflowState, failure_detail, parse_tasks, route};
use crate::engine::{EngineError, Pipeline, Turn};
use crate::facts::{Fact, FactKind};
use crate::gate::{GateBridge, Outcome};
use crate::kernel::size::{Signal, promote};
use crate::kernel::types::Size;
use crate::skills::triggers::set_stage;
use crate::plan_gate::{Depth, NEEDS_PLAN_OPTIONS, NEEDS_PLAN_QUESTION, PlanGate, REQUEST_TYPE_MIN_P, named_paths, needs_plan_card};
use crate::protocol::{Event, Role, TaskId, TextKind};
use crate::subagents::SubagentRunner;

pub struct WorkflowPipeline;

const DIRECT: &str = "!direct ";
const NUDGE: &str = r#"call the plan tool now with {"summary": "<what changes and where, at most 200 characters>", "tasks": [{"id": "T1", "title": "<task>", "steps": ["<step>"], "write_set": ["<path>"], "verification": ["<check>"]}]}"#;
const CONTINUE: &str = "planning is skipped for this turn; continue with the request directly, without the plan tool";

enum Planning {
    Ready(Box<Plan>, GateResult),
    Direct,
    Stopped,
}

impl Pipeline for WorkflowPipeline {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let (prompt, planned) = needs_plan(t, prompt).await;
            let (Some(state), Some(plan_gate), Some(gate)) =
                (t.get::<WorkflowState>(), t.get::<PlanGate>(), t.get::<GateBridge>())
            else {
                return direct(t, prompt).await;
            };
            if !planned {
                return direct(t, prompt).await;
            }
            let (session, turn) = (t.session().clone(), t.number());
            state.set_pending(&session, turn, true);
            plan_gate.set_gate_round(&session, turn, true);
            let planned = get_plan(t, &plan_gate, &gate, &prompt).await;
            state.set_pending(&session, turn, false);
            plan_gate.set_gate_round(&session, turn, false);
            match planned? {
                Planning::Ready(plan, result) => execute(t, &state, &gate, *plan, result).await,
                Planning::Direct => {
                    t.io()
                        .emit(Event::Text {
                            kind: TextKind::Finding,
                            text: "no plan given; running this turn directly".into(),
                            done: true,
                        })
                        .await;
                    t.split().0.refresh_turn_parts();
                    new_round(t, &plan_gate);
                    direct(t, CONTINUE.into()).await
                }
                Planning::Stopped => Ok(()),
            }
        })
    }
}

async fn direct(t: &mut Turn<'_>, prompt: String) -> Result<(), EngineError> {
    let (agent, io) = t.split();
    agent.run(prompt, io).await.map(|_| ())
}

/// Use 1: unavailable or unknown advice uses the plan gate depth.
async fn needs_plan(t: &Turn<'_>, prompt: String) -> (String, bool) {
    if t.get::<DirectTurns>().is_some_and(|d| d.take(t.session())) {
        return (prompt, false);
    }
    if let Some(rest) = prompt.strip_prefix(DIRECT) {
        return (rest.to_string(), false);
    }
    let Some(plan_gate) = t.get::<PlanGate>() else {
        return (prompt, false);
    };
    let wait_ms = t.settings().config.plan.judge_wait_ms;
    if wait_ms == 0 {
        let planned = plan_gate.depth_for(t.session(), t.number(), &prompt).await == Depth::Steps;
        return (prompt, planned);
    }
    let Some(gate) = t.get::<GateBridge>() else {
        return (prompt, false);
    };
    if !gate.asker().has_model_tier() {
        let planned = plan_gate.depth_for(t.session(), t.number(), &prompt).await == Depth::Steps;
        return (prompt, planned);
    }
    let asker = gate.asker().clone();
    let card = needs_plan_card(&prompt, &named_paths(&prompt, &t.shared().root));
    let answer = tokio::time::timeout(
        std::time::Duration::from_millis(wait_ms),
        tokio::task::spawn_blocking(move || {
            let q = Question {
                kind: Kind::Choice,
                text: NEEDS_PLAN_QUESTION.into(),
                options: NEEDS_PLAN_OPTIONS.map(str::to_string).to_vec(),
            };
            asker.ask(Use::NeedsPlan, &teff_gate::protocol::Card { text: card }, &[q]).remove(0)
        }),
    )
    .await;
    // [SOT:plan:request-type-depth] A confident asker answer picks the path; otherwise the plan gate decides.
    let confident = |a: &teff_gate::protocol::Answer, i: usize| a.probabilities.get(i).is_none_or(|p| *p >= REQUEST_TYPE_MIN_P);
    let planned = match answer {
        Ok(Ok(a)) => match a.decoded {
            Decoded::Choice(i @ 0..=3) if confident(&a, i) => i >= 2,
            _ => plan_gate.depth_for(t.session(), t.number(), &prompt).await == Depth::Steps,
        },
        _ => plan_gate.depth_for(t.session(), t.number(), &prompt).await == Depth::Steps,
    };
    (prompt, planned)
}

async fn run(t: &mut Turn<'_>, prompt: String) -> Result<(), EngineError> {
    let (agent, io) = t.split();
    if agent.run(prompt, io).await?.cancelled {
        return Err(EngineError::Cancelled);
    }
    Ok(())
}

/// [`run`] for a prompt the harness wrote: the nudge and the gate's refusals.
async fn run_harness(t: &mut Turn<'_>, prompt: String) -> Result<(), EngineError> {
    let (agent, io) = t.split();
    if agent.run_harness(prompt, io).await?.cancelled {
        return Err(EngineError::Cancelled);
    }
    Ok(())
}

/// A new round in the turn: one more `plan` revision and a clean repeat-failure count.
fn new_round(t: &mut Turn<'_>, plan_gate: &PlanGate) {
    plan_gate.allow_revision(t.session(), t.number(), None);
    t.split().0.reset_repeat_failures();
}

/// The plan the session agent stated this turn, when it has tasks.
fn stated(t: &Turn<'_>, plan_gate: &PlanGate) -> Option<Plan> {
    let stated = plan_gate.current(t.session(), t.number(), None)?;
    let tasks = parse_tasks(stated.tasks.as_ref()?).ok()?;
    Some(Plan { decisions: Vec::new(), understanding: stated.summary, tasks })
}

fn note_understanding(t: &Turn<'_>, text: &str) {
    if let Some(slot) = t.get::<UnderstandingSlot>() {
        slot.0.set(t.session(), text);
    }
}

fn evidence(r: &GateResult) -> String {
    let severity = |s: &teff_gate::Severity| {
        serde_json::to_value(s).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
    };
    let mut lines: Vec<String> =
        r.hard.iter().filter(|c| !c.passed).map(|c| format!("failed {}: {}", c.name, c.detail)).collect();
    lines.extend(r.missing.iter().map(|m| format!("missing {}: {}", m.check, m.detail)));
    lines.extend(
        r.soft
            .iter()
            .filter(|c| !c.passed && !r.missing.iter().any(|m| m.check == c.name && m.detail == c.detail))
            .map(|c| format!("doubt {}: {}", c.name, c.detail)),
    );
    lines.extend(
        r.conflicts.iter().map(|c| format!("conflict {} ({}): {}", c.memory_id, severity(&c.severity), c.summary)),
    );
    lines.join("\n")
}

/// Steps 2 and 3: the plan through the gate bands, a direct fallback, or a stopped turn.
async fn get_plan(
    t: &mut Turn<'_>,
    plan_gate: &PlanGate,
    gate: &GateBridge,
    prompt: &str,
) -> Result<Planning, EngineError> {
    run(t, prompt.to_string()).await?;
    let mut plan = stated(t, plan_gate);
    if plan.is_none() {
        new_round(t, plan_gate);
        run_harness(t, NUDGE.into()).await?;
        plan = stated(t, plan_gate);
    }
    let Some(mut plan) = plan else {
        if t.settings().workflow.gate.on_missing_plan == "direct" {
            return Ok(Planning::Direct);
        }
        return Err(EngineError::Internal("no plan: the model did not call the plan tool with tasks".into()));
    };
    let mut at = Attempt::default();
    let caps = t.settings().workflow.gate.clone();
    loop {
        note_understanding(t, &plan.understanding);
        let result = gate.plan(t, prompt, &plan, at).await;
        let follow = match capped(result.behaviour, at, &caps) {
            Behaviour::Proceed => return Ok(Planning::Ready(Box::new(plan), result)),
            Behaviour::FillGaps => {
                at.fill_rounds += 1;
                let missing: Vec<String> =
                    result.missing.iter().map(|m| format!("{}: {}", m.check, m.detail)).collect();
                format!(
                    "investigate exactly these items, then call the plan tool again (same tasks unless they change): {}",
                    missing.join("; ")
                )
            }
            Behaviour::Replan => {
                at.replans += 1;
                format!("re-plan; treat as constraints: {}", evidence(&result).replace('\n', "; "))
            }
            Behaviour::Escalate => {
                // [SOT:plan:gate-advisory] a yes verdict with rounds used runs the plan with a warning
                if result.verdict == GateVerdict::Yes {
                    let text =
                        format!("the gate has doubts about this plan; running it anyway\n{}", evidence(&result));
                    let mut fact = Fact::new(FactKind::Hook);
                    fact.tool = Some("plan_gate".into());
                    fact.detail = Some(serde_json::json!({ "advisory": true, "weight": result.weight }));
                    t.facts().record(t.session(), t.number(), fact);
                    t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
                    return Ok(Planning::Ready(Box::new(plan), result));
                }
                let text = format!(
                    "the gate did not pass the plan after {} fill rounds and {} re-plans\n{}",
                    at.fill_rounds,
                    at.replans,
                    evidence(&result)
                );
                t.io().emit(Event::Text { kind: TextKind::Question, text, done: true }).await;
                return Ok(Planning::Stopped);
            }
        };
        new_round(t, plan_gate);
        run_harness(t, follow).await?;
        let mut next = stated(t, plan_gate);
        if next.is_none() {
            new_round(t, plan_gate);
            run_harness(t, NUDGE.into()).await?;
            next = stated(t, plan_gate);
        }
        plan = next.unwrap_or(plan);
    }
}

/// Escalate once the rounds spent reach `max_fill_rounds + max_replans`, whatever the gate answered.
fn capped(behaviour: Behaviour, at: Attempt, caps: &config::Gate) -> Behaviour {
    let spent = at.fill_rounds + at.replans;
    if behaviour != Behaviour::Proceed && spent >= caps.max_fill_rounds + caps.max_replans {
        Behaviour::Escalate
    } else {
        behaviour
    }
}

// [SOT:plan:drop-output-only] Drops each command that is only a bare help call; a verification stays, its exit code decides.
async fn drop_output_only(t: &Turn<'_>, plan: &mut Plan) -> Vec<String> {
    let mut emptied = Vec::new();
    for task in &mut plan.tasks {
        let had = task.commands.len() + task.verification.len();
        let (dropped, kept): (Vec<String>, Vec<String>) = std::mem::take(&mut task.commands).into_iter().partition(|c| output_only(c));
        task.commands = kept;
        for command in dropped {
            let text = format!("{}: dropped command `{command}`: it only probes help", task.id);
            t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
        }
        if had > 0 && task.commands.is_empty() && task.verification.is_empty() && task.write_set.is_empty() {
            emptied.push(task.id.clone());
        }
    }
    emptied
}

/// A bare help call: one program and `--help` or `-h` as its only argument.
fn output_only(command: &str) -> bool {
    let words: Vec<String> = command.split_whitespace().map(str::to_lowercase).collect();
    words.len() == 2 && matches!(words[1].as_str(), "--help" | "-h")
}

// [SOT:gate:no-git-check] Drops each command and verification with a git part when there is no repository and no command makes one.
async fn drop_git_verification(t: &Turn<'_>, plan: &mut Plan) -> Vec<String> {
    if t.shared().root.ancestors().any(|p| p.join(".git").exists()) {
        return Vec::new();
    }
    let git = |c: &str, sub: Option<&str>| command_parts(c).iter().any(|part| git_word(part, sub));
    let creates = plan
        .tasks
        .iter()
        .flat_map(|task| task.commands.iter().chain(&task.verification))
        .any(|c| git(c, Some("init")) || git(c, Some("clone")));
    if creates {
        return Vec::new();
    }
    let mut emptied = Vec::new();
    for task in &mut plan.tasks {
        let had = task.commands.len() + task.verification.len();
        let (dropped, kept): (Vec<String>, Vec<String>) =
            std::mem::take(&mut task.commands).into_iter().partition(|c| git(c, None));
        task.commands = kept;
        for command in dropped {
            let text = format!("{}: dropped command `{command}`: it needs a git repository and this project has none", task.id);
            t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
        }
        let (dropped, kept): (Vec<String>, Vec<String>) =
            std::mem::take(&mut task.verification).into_iter().partition(|c| git(c, None));
        task.verification = kept;
        for command in dropped {
            let text = format!("{}: dropped verification `{command}`: it needs a git repository and this project has none", task.id);
            t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
        }
        if had > 0 && task.commands.is_empty() && task.verification.is_empty() && task.write_set.is_empty() {
            emptied.push(task.id.clone());
        }
    }
    emptied
}

/// Steps 4 to 6 over the plan the gate passed.
async fn execute(
    t: &mut Turn<'_>,
    state: &WorkflowState,
    gate: &Arc<GateBridge>,
    mut plan: Plan,
    result: GateResult,
) -> Result<(), EngineError> {
    // [SOT:workflow:shared-check] A verification command a later task also lists runs only at the last of them.
    let mut emptied = Vec::new();
    for i in 0..plan.tasks.len() {
        let later: Vec<String> =
            plan.tasks[i + 1..].iter().flat_map(|t| t.verification.iter().map(|c| c.trim().to_string())).collect();
        // A command that repeats a verification of this task or a later one is left to that verification.
        let repeated: Vec<String> = later.iter().cloned().chain(plan.tasks[i].verification.iter().map(|c| c.trim().to_string())).collect();
        let task = &mut plan.tasks[i];
        let had = task.commands.len();
        task.commands.retain(|c| !repeated.contains(&c.trim().to_string()));
        let dropped = had > task.commands.len();
        task.verification.retain(|c| !later.contains(&c.trim().to_string()));
        if dropped && task.commands.is_empty() && task.verification.is_empty() && task.write_set.is_empty() {
            emptied.push(task.id.clone());
        }
    }
    emptied.extend(drop_output_only(t, &mut plan).await);
    emptied.extend(drop_git_verification(t, &mut plan).await);
    for id in &emptied {
        let text = format!("{id}: skipped: nothing is left to run after dropping its commands");
        t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
        gate.set_outcome(id, Outcome::Aborted, None);
    }
    plan.tasks.retain(|task| !emptied.contains(&task.id));
    let size = planned_size(&plan);
    if !stages_pass(t, Point::Plan, size).await {
        for task in &plan.tasks {
            gate.set_outcome(&task.id, Outcome::Aborted, None);
        }
        return Ok(());
    }
    if qualifies(&plan, &t.settings().workflow.waves) {
        return execute_waves(t, state, gate, plan, result, size).await;
    }
    let runner: Arc<dyn TaskRunner> = state.runner().unwrap_or_else(|| Arc::new(DefaultRunner::default()));
    let git = state.git();
    if let Some(git) = &git
        && let Err(reason) = git.plan_start(t, &plan).await
    {
        t.io().emit(Event::Text { kind: TextKind::Error, text: reason, done: true }).await;
        for task in &plan.tasks {
            gate.set_outcome(&task.id, Outcome::Aborted, None);
        }
        return Ok(());
    }
    let (session, turn) = (t.session().clone(), t.number());
    let mut reports: Vec<TaskReport> = Vec::new();
    let mut stopped = false;
    // Approved tasks: the row and the outcome wait for the deferred checks and the blocking stages.
    let mut postponed: Vec<(usize, RoutedTask, f32, Option<f32>)> = Vec::new();
    for task in &plan.tasks {
        if stopped || t.cancelled() {
            gate.set_outcome(&task.id, Outcome::Aborted, None);
            continue;
        }
        let (difficulty, static_part, judge_part) = rate(t, gate, task).await;
        let confidence = confidence(&result, &task.id);
        let role = route(confidence, difficulty, &t.settings().workflow.routing);
        status(t, task, role, format!("difficulty {difficulty:.2} confidence {confidence:.2}")).await;
        let mut routed = RoutedTask { task: task.clone(), role, difficulty, confidence, attempt: 1, fix: None };
        let record = |t: &Turn<'_>, routed: &RoutedTask, outcome: &'static str| {
            let row = Row {
                session: &session,
                turn,
                task: routed,
                static_difficulty: static_part,
                judge_difficulty: judge_part,
                outcome,
            };
            store::record(t.db(), row);
        };
        let mut report = runner.run(t, &plan, &routed).await;
        if t.cancelled() {
            record(t, &routed, "aborted");
            gate.set_outcome(&task.id, Outcome::Aborted, None);
            stopped = true;
            continue;
        }
        if failed(&report) && (!reviewer_error(&report) || writer_faults(&report)) {
            record(t, &routed, "failure");
            routed.attempt = 2;
            routed.role = Role::Implementor;
            routed.fix = Some(issues(&report));
            status(t, task, Role::Implementor, "review failed; one fix attempt".into()).await;
            if t.cancelled() {
                record(t, &routed, "aborted");
                gate.set_outcome(&task.id, Outcome::Aborted, None);
                stopped = true;
                continue;
            }
            report = runner.run(t, &plan, &routed).await;
            if t.cancelled() {
                record(t, &routed, "aborted");
                gate.set_outcome(&task.id, Outcome::Aborted, None);
                stopped = true;
                continue;
            }
        }
        let bad = failed(&report);
        if bad {
            record(t, &routed, "failure");
            gate.set_outcome(&task.id, Outcome::Failure, None);
        } else {
            postponed.push((reports.len(), routed.clone(), static_part, judge_part));
        }
        if let Some(git) = &git {
            git.task_done(t, &plan, &routed, &report).await;
        }
        if bad {
            let how = if reviewer_error(&report) { "failed, the reviewer erred twice" } else { "failed review twice" };
            let text = format!("task {} {how}:\n{}", task.id, issues(&report).join("\n"));
            t.io().emit(Event::Text { kind: TextKind::Error, text, done: true }).await;
            stopped = true;
        }
        reports.push(report);
    }
    let ran = !stopped && !t.cancelled();
    let worked = ran && stages_pass(t, Point::Work, size).await;
    let passed = worked && run_deferred(t, &plan, &mut reports).await;
    // A blocking stage holds the plan: nothing of it ships.
    let held = (ran && !worked) || (passed && !closing_stages(t, size).await);
    for (i, routed, static_part, judge_part) in postponed {
        let bad = ran && (held || !reports[i].ok);
        let row = Row {
            session: &session,
            turn,
            task: &routed,
            static_difficulty: static_part,
            judge_difficulty: judge_part,
            outcome: if bad { "failure" } else { "success" },
        };
        store::record(t.db(), row);
        gate.set_outcome(&routed.task.id, if bad { Outcome::Failure } else { Outcome::Success }, None);
    }
    // A deferred check that never ran or was cut off leaves its task unverified: the git flow commits nothing of it.
    if !passed && (!worked || t.cancelled()) {
        reports.iter_mut().filter(|r| !r.deferred.is_empty()).for_each(|r| r.ok = false);
    }
    if held {
        reports.iter_mut().for_each(|r| r.ok = false);
    }
    if let Some(git) = &git {
        git.plan_done(t, &plan, &reports).await;
    }
    Ok(())
}

/// A plan that qualifies: ordered waves, each with its gate, one review, one fix pass and its ship.
async fn execute_waves(t: &mut Turn<'_>, state: &WorkflowState, gate: &Arc<GateBridge>, plan: Plan, result: GateResult, size: Size) -> Result<(), EngineError> {
    let settings = t.settings().clone();
    let waves = match plan_waves(&plan, &settings.workflow.waves) {
        Ok(waves) => waves,
        Err(e) => {
            abort_plan(t, gate, &plan, e.to_string()).await;
            return Ok(());
        }
    };
    let runner: Arc<dyn TaskRunner> = state.runner().unwrap_or_else(|| Arc::new(DefaultRunner::default()));
    let (flow, opts, root) = (state.git(), WaveOpts::from_cfg(&settings.workflow, settings.config.subagents.max), t.shared().root.clone());
    let simple = opts.ship.is_none();
    if simple && let Some(flow) = &flow && let Err(reason) = flow.plan_start(t, &plan).await {
        abort_plan(t, gate, &plan, reason).await;
        return Ok(());
    }
    let project = teff_store::ProjectRef { id: String::new(), name: String::new(), root: root.clone(), is_git: root.ancestors().any(|p| p.join(".git").exists()) };
    let git = crate::git::Git::open(&root, &project);
    let pr = opts.ship == Some(crate::git::waves::ShipMode::Pr);
    let origin = if pr { crate::git::runner::origin_url_of(&root).await } else { None };
    let repo = pr.then(|| crate::repo::open(&settings.workflow.repo, origin.as_deref()));
    let ci = (settings.workflow.ci.when != "off").then(|| crate::ci::open(&settings.workflow.ci, &root));
    let hooks = if settings.workflow.waves.specs == "off" { None } else { super::artifacts::hooks(&root, &settings.workflow.waves) };
    let board = t.get::<WaveBoard>();
    let exec = TurnExec::new(t, runner, gate.clone(), flow.clone(), &plan, &result);
    let plan_id = exec.plan_id().to_string();
    {
        let wave_git = git.as_ref().filter(|_| !simple).map(|git| crate::git::waves::WaveGit { git, cfg: &settings.workflow.git, plan_id: &plan_id, repo: repo.as_deref() });
        let env = WaveEnv {
            plan: &plan,
            exec: &exec,
            git: wave_git.as_ref().map(|g| g as &dyn WaveGitOps),
            ci: ci.as_deref(),
            hooks: hooks.as_deref().into_iter().collect(),
            board: board.as_deref(),
            opts,
        };
        run_waves(&waves, &env).await;
    }
    let (t, mut reports) = exec.finish();
    let ran = !t.cancelled() && reports.iter().all(|r| r.ok);
    // `work` and `check` ran before each wave shipped.
    if ran && size == Size::Large && !stages_pass(t, Point::Verify, size).await {
        reports.iter_mut().for_each(|r| r.ok = false);
    }
    if simple && let Some(flow) = &flow {
        flow.plan_done(t, &plan, &reports).await;
    }
    Ok(())
}

/// The size of a planned run, by the kernel's promotion rules over its plan.
pub(crate) fn planned_size(plan: &Plan) -> Size {
    let files: HashSet<&String> = plan.tasks.iter().flat_map(|task| &task.write_set).collect();
    let signal = Signal {
        files_written: files.len(),
        declared_checks: plan.tasks.iter().any(|task| !task.commands.is_empty() || !task.verification.is_empty()),
        plan_needed: plan.tasks.len() > 1,
    };
    promote(Size::Small, &signal)
}

/// Runs the extra stages of `point`; `false` when a blocking one paused the run.
pub(crate) async fn stages_pass(t: &mut Turn<'_>, point: Point, size: Size) -> bool {
    set_stage(t.shared(), t.session(), point.as_str());
    match run_at(t, point, size).await {
        StageOutcome::Blocked { .. } if t.cancelled() => false,
        StageOutcome::Blocked { tail, .. } => {
            t.io().emit(Event::Paused { reason: tail, until: None }).await;
            false
        }
        StageOutcome::Passed | StageOutcome::Advised(_) => true,
    }
}

/// The points after the work: `check` for every size, `verify` for the size that has that stage.
pub(crate) async fn closing_stages(t: &mut Turn<'_>, size: Size) -> bool {
    stages_pass(t, Point::Check, size).await && (size != Size::Large || stages_pass(t, Point::Verify, size).await)
}

/// A refused wave plan or a failed start: every task aborted, the reason shown.
async fn abort_plan(t: &Turn<'_>, gate: &GateBridge, plan: &Plan, why: String) {
    for task in &plan.tasks {
        gate.set_outcome(&task.id, Outcome::Aborted, None);
    }
    t.io().emit(Event::Text { kind: TextKind::Error, text: why, done: true }).await;
}

// [SOT:workflow:deferred-check] Each check an early task deferred runs once after the last task; a failure fails that task.
async fn run_deferred(t: &Turn<'_>, plan: &Plan, reports: &mut [TaskReport]) -> bool {
    let root = t.shared().root.clone();
    let mut all = true;
    for (task, report) in plan.tasks.iter().zip(reports.iter_mut()) {
        for command in report.deferred.clone() {
            if t.cancelled() {
                return false;
            }
            let run = crate::gate::runner::run(&command, &root, t.io()).await;
            if run.ok {
                continue;
            }
            if t.cancelled() {
                return false;
            }
            let text = format!("task {}'s check still fails after the last task: {command}: {}", task.id, failure_detail(&run));
            t.io().emit(Event::Text { kind: TextKind::Error, text, done: true }).await;
            report.ok = false;
            all = false;
        }
    }
    all
}

pub(in crate::workflow) fn failed(r: &TaskReport) -> bool {
    !r.ok || r.review.as_ref().is_some_and(|v| !v.approved)
}

/// The reviewer itself failed; a fix attempt would answer its error, not the work.
pub(in crate::workflow) fn reviewer_error(r: &TaskReport) -> bool {
    r.review.as_ref().is_some_and(|v| v.issues.iter().any(is_reviewer_error))
}

fn is_reviewer_error(i: &crate::workflow::Issue) -> bool {
    i.text.starts_with(SubagentRunner::REVIEWER_ERROR)
}

/// Gate issues, failed declared commands or audit blockers beside a reviewer error: the writer owes a fix.
pub(in crate::workflow) fn writer_faults(r: &TaskReport) -> bool {
    r.review.as_ref().is_some_and(|v| v.issues.iter().any(|i| !is_reviewer_error(i) && !i.severity.eq_ignore_ascii_case("minor")))
}

pub(in crate::workflow) fn issues(r: &TaskReport) -> Vec<String> {
    let found: Vec<String> = r
        .review
        .iter()
        .flat_map(|v| &v.issues)
        .map(|i| format!("{} {}: {}", i.severity, i.location, i.text))
        .collect();
    if found.is_empty() { vec![r.summary.clone()] } else { found }
}

pub(in crate::workflow) async fn status(t: &Turn<'_>, task: &TaskPlan, role: Role, reason: String) {
    t.io()
        .emit(Event::Status {
            role: Role::Orchestrator,
            task: Some(TaskId(task.id.clone())),
            verb: "routed".into(),
            target: super::route::label(role).into(),
            reason: Some(reason),
        })
        .await;
}

/// The task's difficulty: the larger of the static score and the judge's, then each of the two.
pub(in crate::workflow) async fn rate(t: &Turn<'_>, gate: &GateBridge, task: &TaskPlan) -> (f32, f32, Option<f32>) {
    let weights = t.settings().config.routing.difficulty.clone();
    let (index, db, asker, task) = (t.shared().index.clone(), t.db().clone(), gate.asker().clone(), task.clone());
    let rated = tokio::task::spawn_blocking(move || {
        let failed = store::failed_paths(&db);
        let importers = |path: &str| {
            if path.ends_with('/') || std::path::Path::new(path).is_absolute() || path.starts_with("../") {
                return 0;
            }
            index
                .as_ref()
                .and_then(|idx| {
                    let symbols = idx.top_symbols(path, 5).ok()?;
                    symbols.iter().filter_map(|s| idx.caller_count(&s.id).ok()).max()
                })
                .unwrap_or(0)
        };
        let prior = |path: &str| {
            let entry = [path.to_string()];
            failed.iter().any(|f| inside(f, &entry) || inside(path, std::slice::from_ref(f)))
        };
        let cx = DifficultyCx { weights: &weights, importers: &importers, prior_failure: &prior };
        let (score, _) = static_difficulty(&task, &cx);
        (score, judge_difficulty(&asker, &task))
    })
    .await;
    let (score, judge) = rated.unwrap_or((1.0, None));
    (score.max(judge.unwrap_or(score)), score, judge)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_loop_escalates_at_the_round_cap_whatever_the_gate_says() {
        let caps = config::Gate { max_fill_rounds: 2, max_replans: 1, ..Default::default() };
        let spent = |fill_rounds, replans| Attempt { fill_rounds, replans };
        for b in [Behaviour::FillGaps, Behaviour::Replan] {
            assert_eq!(capped(b, spent(1, 1), &caps), b);
            assert_eq!(capped(b, spent(2, 1), &caps), Behaviour::Escalate);
            assert_eq!(capped(b, spent(0, 3), &caps), Behaviour::Escalate);
        }
        assert_eq!(capped(Behaviour::Proceed, spent(2, 1), &caps), Behaviour::Proceed);
        assert_eq!(capped(Behaviour::Escalate, spent(0, 0), &caps), Behaviour::Escalate);
    }
}
