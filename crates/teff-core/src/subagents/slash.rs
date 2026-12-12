//! `/name task` starts the agent `name` at depth 1 for every agent file that sets `slash = true`.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Manager;
use crate::commands::{Command, CommandSpec, Registry};
use crate::config::Settings;
use crate::engine::CommandCx;

/// The command of one agent: `/name task` hands the task to that agent through the manager.
#[allow(dead_code)]
pub struct AgentCommand {
    spec: CommandSpec,
    name: String,
    manager: Arc<Manager>,
}

impl Command for AgentCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        let _ = (args, cx);
        unimplemented!("45-03a: AgentCommand::run")
    }
}

// [SOT:agents:slash] One command per resolved agent with `slash = true`; the warnings of the skipped ones come back.
pub fn register(registry: &Registry, settings: &Settings, manager: &Arc<Manager>) -> Vec<String> {
    let _ = (registry, settings, manager);
    Vec::new()
}
