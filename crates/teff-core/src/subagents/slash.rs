//! `/name task` starts the agent `name` at depth 1 for every agent file that sets `slash = true`.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::{Manager, SpawnRequest, SubRole};
use crate::agents;
use crate::commands::{Command, CommandSpec, Registry, complain};
use crate::config::Settings;
use crate::engine::CommandCx;

/// Characters of an agent description in a command summary.
const SUMMARY_CHARS: usize = 60;

// [SOT:agents:slash-skipped] The lines `register` skipped, kept on the builder to show once at the first turn.
pub struct Skipped(pub std::sync::Mutex<Vec<String>>);

/// The command of one agent: `/name task` hands the task to that agent through the manager.
pub struct AgentCommand {
    spec: CommandSpec,
    name: String,
    role: SubRole,
    manager: Arc<Manager>,
}

impl AgentCommand {
    pub fn new(name: &str, description: &str, role: SubRole, manager: Arc<Manager>) -> Self {
        let summary: String = description.chars().take(SUMMARY_CHARS).collect();
        AgentCommand {
            spec: CommandSpec::new(name, &summary, &format!("/{name} <task>")).agent(),
            name: name.to_string(),
            role,
            manager,
        }
    }
}

impl Command for AgentCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let goal = args.trim();
            if goal.is_empty() {
                complain(cx, &format!("usage: /{} <task>", self.name));
                return;
            }
            let Some(spawn_cx) = self.manager.cx_of_session(cx.session()) else {
                complain(cx, "agents are not ready yet; try again after the first prompt");
                return;
            };
            let req = SpawnRequest {
                role: self.role,
                task: None,
                goal: goal.to_string(),
                context: Vec::new(),
                write_set: Vec::new(),
                checks: Vec::new(),
                commands: Vec::new(),
                agent: Some(self.name.clone()),
            };
            let pending = self.manager.submit(spawn_cx, req);
            let manager = self.manager.clone();
            tokio::spawn(async move {
                let result = pending.result().await;
                manager.park(vec![result]);
            });
        })
    }
}

// [SOT:agents:slash] One command per resolved agent with `slash = true`; the warnings of the skipped ones come back.
pub fn register(registry: &Registry, settings: &Settings, manager: &Arc<Manager>) -> Vec<String> {
    let mut warnings = Vec::new();
    for name in agents::defined(settings) {
        let Ok(agent) = agents::resolve(&name, settings) else { continue };
        if !agent.slash {
            continue;
        }
        if registry.find(&name).is_some() {
            warnings.push(format!("{name}: a command of that name exists; rename the agent file"));
            continue;
        }
        let Some(role) = agent.base.sub_role() else {
            warnings.push(format!("{name}: slash needs a base that can run as a sub-agent"));
            continue;
        };
        registry.register(Arc::new(AgentCommand::new(&name, &agent.description, role, manager.clone())));
    }
    warnings
}