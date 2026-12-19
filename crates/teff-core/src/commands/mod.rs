//! Slash commands: the registry every feature registers into, the generic menu protocol, and
//! the session commands (`/help` `/config` `/mode` `/stats` `/compact` `/handoff` `/new`
//! `/resume` `/quit` `/init` `/model` `/hooks` `/output-style*`).
//!
//! A later deliverable registers in its own `install`:
//! `b.get::<Registry>().unwrap().register(Arc::new(MyCommand::new()))`; the registry is
//! installed earlier in the wiring order.

use std::sync::Arc;

use crate::engine::EngineBuilder;
use crate::session::Prepared;

mod agent_config;
mod builtin;
pub mod budget_cmd;
mod cache_cmd;
mod config_menu;
pub mod confirm;
pub mod controls;
mod context_cmd;
mod group;
mod harness_cmd;
mod hooks_cmd;
mod init;
mod menu;
mod model;
mod models_screen;
pub(crate) mod primaries;
mod registry;
mod resume;
pub mod screens;
pub mod settings_decisions;
pub mod settings_first;
pub mod settings_groups;
pub mod settings_index;
pub mod settings_units;
mod stats_cmd;
pub mod table_md;

pub use agent_config::{AGENT_ROLES, AgentConfig, RoleRow, role_rows, rows as agent_rows};
pub use builtin::{Handoff, HandoffSlot, OUTPUT_STYLE_KEY, stored_style, style_name};
pub use menu::{
    applied, close_menu, complain, menu_key, menu_key_prompt, menu_row, open_menu, say, say_lines,
    say_sections, section, section_rule,
};
pub use registry::{Command, CommandSpec, Opt, Registry, refuses_args};

/// The columns of a list of models; a menu with them draws the price heads and keeps the prices at its right edge.
pub const MODEL_COLUMNS: [&str; 3] = ["model", "in / 1M", "out / 1M"];
pub use resume::{SessionSummary, format_time, recent_sessions, resolve_session, session_groups};

/// The three orchestrator commands the engine's host handles (05-workflow/04); their args are
/// the numbers of the orchestrators that exist, which the front end fills in from `Orchestrators`.
fn orchestrator_specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("handoff-next", "Hand the work to a fresh orchestrator", "/handoff-next [note]"),
        CommandSpec::new("orchestrator", "List or switch orchestrator sessions", "/orchestrator [n]"),
        CommandSpec::new("orchestrator-kill", "Remove an orchestrator session", "/orchestrator-kill [n]"),
    ]
}

/// Creates the registry, registers this deliverable's commands, and puts it in the builder's
/// slots (and as the engine's `Commands`).
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let registry = Arc::new(Registry::new());
    let mut all: Vec<Arc<dyn Command>> = vec![
        Arc::new(builtin::Help::default()),
        Arc::new(config_menu::ConfigCommand::new(p.home.clone(), p.launch.clone())),
        Arc::new(builtin::Mode::default()),
        Arc::new(builtin::OutputStyleMenu::default()),
        Arc::new(builtin::OutputStyleEfficient::default()),
        Arc::new(builtin::OutputStyleDescriptive::default()),
        Arc::new(stats_cmd::StatsCommand::new(p.home.clone())),
        Arc::new(budget_cmd::BudgetCommand::default()),
        Arc::new(context_cmd::ContextCommand::default()),
        Arc::new(builtin::Compact::default()),
        Arc::new(builtin::HandoffCommand::default()),
        Arc::new(builtin::New::default()),
        Arc::new(resume::ResumeCommand::default()),
        Arc::new(resume::RenameCommand::default()),
        Arc::new(builtin::Quit::default()),
        Arc::new(init::InitCommand::default()),
        Arc::new(model::ModelCommand::new(p.home.clone(), p.launch.clone())),
        Arc::new(hooks_cmd::Hooks::new(p.home.clone())),
        Arc::new(harness_cmd::HarnessCommand::default()),
        Arc::new(group::GroupCommand::session()),
        Arc::new(crate::workflow::waves::view::WavesCommand::default()),
    ];
    all.push(Arc::new(agent_config::AgentConfig::new(p.home.clone(), p.launch.clone())));
    for role in AGENT_ROLES {
        all.push(Arc::new(agent_config::AgentConfig::for_role(
            p.home.clone(),
            p.launch.clone(),
            role,
        )));
    }
    all.push(Arc::new(cache_cmd::CacheCommand::new(p.home.clone())));
    for command in all {
        registry.register(command);
    }
    for spec in orchestrator_specs() {
        registry.register_spec(spec);
    }
    b.put(registry.clone());
    b.commands(registry);
}
