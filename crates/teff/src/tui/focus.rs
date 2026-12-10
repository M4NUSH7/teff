//! The focus view (ADR 0006 C.3): the screen follows one subagent while the orchestrator's own
//! lines wait. Pure state; the lines it makes are printed by the shell.

use teff_core::protocol::{AgentId, Role};

use crate::transcript::{Line, LineKind, Span, Style};

/// What a focused agent's screen holds back until the user returns.
pub struct Focus {
    pub agent: AgentId,
    pub role: Role,
    /// The agent's display id (`I-A12F`), when its session is known.
    display: Option<String>,
    /// The orchestrator's lines, printed on return.
    held: Vec<Line>,
}

/// The role an agent id was made for (`worker-2` is `worker`).
fn label(agent: &AgentId) -> &str {
    agent.0.rsplit_once('-').map_or(agent.0.as_str(), |(label, _)| label)
}

/// The role of an agent that is not in the list, from its id.
pub fn role_of(agent: &AgentId) -> Role {
    match label(agent) {
        "implementor" => Role::Implementor,
        "reviewer" => Role::Reviewer,
        _ => Role::Worker,
    }
}

fn rule(spans: Vec<Span>) -> Line {
    Line::new(LineKind::Status, spans)
}

impl Focus {
    pub fn new(agent: AgentId, role: Role) -> Self {
        Focus { agent, role, display: None, held: Vec::new() }
    }

    pub fn set_display(&mut self, display: Option<String>) {
        self.display = display;
    }

    /// `── implementor-1 · I-A12F · implementor · esc to return ──`, the name in `agent`, the rest `dim`.
    pub fn rule(&self) -> Line {
        let id = self.display.as_ref().map_or_else(String::new, |d| format!(" \u{b7} {d}"));
        rule(vec![
            Span::new("\u{2500}\u{2500} ", Style::Dim),
            Span::new(self.agent.0.clone(), Style::Agent),
            Span::new(
                format!("{id} \u{b7} {} \u{b7} esc to return \u{2500}\u{2500}", label(&self.agent)),
                Style::Dim,
            ),
        ])
    }

    /// Follows another agent; what the orchestrator said meanwhile stays held.
    pub fn retarget(&mut self, agent: AgentId, role: Role) {
        self.agent = agent;
        self.role = role;
    }

    /// Keeps lines of the orchestrator for the return.
    pub fn hold(&mut self, lines: Vec<Line>) {
        self.held.extend(lines);
    }

    /// `── back to orchestrator ──` and then what the orchestrator said meanwhile.
    pub fn back(self, name: &str) -> Vec<Line> {
        let mut out = vec![rule(vec![Span::new(
            format!("\u{2500}\u{2500} back to {name} \u{2500}\u{2500}"),
            Style::Dim,
        )])];
        out.extend(self.held);
        out
    }
}
