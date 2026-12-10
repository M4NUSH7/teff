//! The wave gate: the `waves.gate` commands, then the wave's tests, each run once.

use std::path::Path;

use super::run::WaveExec;
use super::{CheckOutcome, Wave};
use crate::config::vars::{Shell, Template, VarSource, VarValue};
use crate::config::{Checks, WavesCfg};
use crate::gate::affected::{Affected, affected_packages, scoped_test_command};

/// The values a gate template can name.
pub struct WaveVars<'a> {
    pub checks: &'a Checks,
    pub plan_id: &'a str,
    pub wave: &'a Wave,
    pub changed: &'a [String],
    pub affected: &'a Affected,
}

impl VarSource for WaveVars<'_> {
    fn get(&self, name: &str) -> Option<VarValue> {
        let text = |v: &Option<String>| VarValue::Str(v.clone().unwrap_or_default());
        Some(match name {
            "cfg.checks.typecheck" => text(&self.checks.typecheck),
            "cfg.checks.test" => text(&self.checks.test),
            "cfg.checks.lint" => text(&self.checks.lint),
            "wave.id" => VarValue::Str(self.wave.id.clone()),
            "plan.id" => VarValue::Str(self.plan_id.to_string()),
            "git.base_sha" => VarValue::Str(self.wave.base_sha.clone()),
            "changed.files" => VarValue::List(self.changed.to_vec()),
            "affected.packages" => VarValue::List(self.affected.packages.clone()),
            _ => return None,
        })
    }
}

/// The shell the check runner runs a command in.
fn native_shell() -> Shell {
    if cfg!(windows) { Shell::PowerShell } else { Shell::Posix }
}

/// A template with its `${cfg.checks.*}` references replaced by the configured commands: those are commands, not arguments.
fn with_checks(source: &str, checks: &Checks) -> String {
    let mut text = source.to_string();
    for (name, value) in [("typecheck", &checks.typecheck), ("test", &checks.test), ("lint", &checks.lint)] {
        let command = value.clone().unwrap_or_default().replace("${", "$${");
        text = text.replace(&format!("${{cfg.checks.{name}}}"), &command);
    }
    text
}

/// The commands of one wave gate and the templates that did not render.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GateCommands {
    pub commands: Vec<String>,
    pub errors: Vec<String>,
}

/// The gate commands of a wave: rendered templates without the empty ones, then the scoped test command.
pub fn wave_commands(cfg: &WavesCfg, checks: &Checks, wave: &Wave, plan_id: &str, changed: &[String], root: &Path) -> GateCommands {
    let test = checks.test.as_deref().filter(|t| !t.trim().is_empty()).filter(|_| cfg.tests != "off");
    let affected = if test.is_some() { affected_packages(root, changed) } else { Affected::default() };
    let vars = WaveVars { checks, plan_id, wave, changed, affected: &affected };
    let mut out = GateCommands::default();
    for source in &cfg.gate {
        // Every other value is quoted for the shell that runs the command (a file name is one argument).
        match Template::parse(&with_checks(source, checks), Default::default()).and_then(|t| t.render(&vars, native_shell())) {
            Ok(command) if command.trim().is_empty() => {}
            Ok(command) => out.commands.push(command),
            Err(e) => out.errors.push(format!("{source}: {e}")),
        }
    }
    if let Some(test) = test {
        out.commands.push(scoped_test_command(test, &affected, cfg.tests != "full"));
    }
    out
}

/// What the gate found: one outcome per command, and the failing output of each.
#[derive(Clone, Debug, Default)]
pub struct WaveGate {
    pub checks: Vec<CheckOutcome>,
    pub failures: Vec<String>,
}

impl WaveGate {
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|c| c.passed)
    }
}

// [SOT:wf:wavegate] The wave gate: each command once through the check runner, every result kept; a template error is a failed check.
pub async fn run_gate(exec: &dyn WaveExec, commands: &GateCommands) -> WaveGate {
    let mut gate = WaveGate::default();
    for error in &commands.errors {
        gate.checks.push(CheckOutcome { task: None, command: error.clone(), passed: false });
        gate.failures.push(format!("gate template: {error}"));
    }
    for command in &commands.commands {
        if exec.cancelled() {
            break;
        }
        let run = exec.check(command).await;
        gate.checks.push(CheckOutcome { task: None, command: command.clone(), passed: run.ok });
        if !run.ok {
            gate.failures.push(format!("{command}: {}", run.detail));
        }
    }
    gate
}
