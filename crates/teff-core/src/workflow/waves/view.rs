//! `/waves`: the wave plan with each wave's state and the agents' display ids (22/01).

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;

use super::Wave;
use crate::commands::{Command, CommandSpec, say_lines};
use crate::engine::CommandCx;
use crate::subagents::Manager;

/// Where a wave stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaveState {
    Pending,
    Running,
    Gate,
    Review,
    Ci,
    Shipped,
    Failed,
}

impl WaveState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Gate => "gate",
            Self::Review => "review",
            Self::Ci => "ci",
            Self::Shipped => "shipped",
            Self::Failed => "failed",
        }
    }
}

struct Row {
    wave: Wave,
    state: WaveState,
    done: usize,
}

#[derive(Default)]
struct Plan {
    rows: Vec<Row>,
    findings: Vec<String>,
}

/// The session's wave plan and each wave's state, shared by the engine and `/waves`.
#[derive(Default)]
pub struct WaveBoard {
    plan: Mutex<Plan>,
}

impl WaveBoard {
    fn lock(&self) -> std::sync::MutexGuard<'_, Plan> {
        self.plan.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Replaces the plan: every wave pending.
    pub fn set(&self, waves: &[Wave], findings: &[String]) {
        let rows = waves.iter().map(|w| Row { wave: w.clone(), state: WaveState::Pending, done: 0 }).collect();
        *self.lock() = Plan { rows, findings: findings.to_vec() };
    }

    pub fn state(&self, wave: &str, state: WaveState) {
        if let Some(row) = self.lock().rows.iter_mut().find(|r| r.wave.id == wave) {
            row.state = state;
        }
    }

    pub fn done(&self, wave: &str, done: usize) {
        if let Some(row) = self.lock().rows.iter_mut().find(|r| r.wave.id == wave) {
            row.done = done;
        }
    }

    pub fn state_of(&self, wave: &str) -> Option<WaveState> {
        self.lock().rows.iter().find(|r| r.wave.id == wave).map(|r| r.state)
    }

    /// One line per wave, `agents` giving the display ids of a task's agents.
    pub fn lines(&self, agents: &dyn Fn(&str) -> Vec<String>) -> Vec<String> {
        let plan = self.lock();
        if plan.rows.is_empty() {
            return vec!["no wave plan in this session".into()];
        }
        let mut lines = vec![format!("{} waves", plan.rows.len())];
        for row in &plan.rows {
            let tasks: Vec<String> = row
                .wave
                .tasks
                .iter()
                .map(|t| {
                    let ids = agents(t);
                    if ids.is_empty() { t.clone() } else { format!("{t} ({})", ids.join(", ")) }
                })
                .collect();
            lines.push(format!("{} {} {}/{}: {}", row.wave.id, row.state.label(), row.done, row.wave.tasks.len(), tasks.join(", ")));
        }
        lines.extend(plan.findings.iter().map(|f| format!("finding: {f}")));
        lines
    }
}

pub struct WavesCommand {
    spec: CommandSpec,
}

impl Default for WavesCommand {
    fn default() -> Self {
        Self {
            spec: CommandSpec::new("waves", "the wave plan and each wave's state", "/waves"),
        }
    }
}

impl Command for WavesCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(board) = cx.get::<WaveBoard>() else {
                say_lines(cx, &["no wave plan in this session".to_string()]).await;
                return;
            };
            let manager: Option<Arc<Manager>> = cx.get::<Manager>();
            let agents = |task: &str| -> Vec<String> {
                let Some(manager) = &manager else { return Vec::new() };
                manager
                    .snapshot()
                    .iter()
                    .filter(|r| r.task.as_ref().is_some_and(|t| t.0 == task))
                    .filter_map(|r| manager.display_of(&r.agent))
                    .collect()
            };
            let lines = board.lines(&agents);
            say_lines(cx, &lines).await;
        })
    }
}
