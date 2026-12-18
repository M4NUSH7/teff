//! The active-agents list under the mode line (ADR 0006 A.9, C.3; ADR 0007): which subagents
//! run or finished, what each is doing, and the row the user has selected. Pure state.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use teff_core::protocol::{AgentId, Event, MessageKind, MessageStatus, Role, SessionId};
use teff_core::subagents::display::{Known, display_id, initial_of, peer_sessions};
use teff_core::subagents::{AgentState, label_of};

use super::view::{clip, elapsed, spread, width_of};
use crate::transcript::{Line, LineKind, Span, Style, status_body, tool_action};

/// Agents listed before `+n more`.
pub const MAX_AGENTS: usize = 4;
/// The column of an agent's name: wide enough for `implementor-12`.
const NAME_COLS: usize = 14;
/// The hint under the list while nothing in it is selected.
const HINT: &str = "    \u{2193} select \u{b7} enter to talk to an agent";

/// The moment `ms` (milliseconds since 1970 in UTC) on this process's clock; a past one is now.
fn due_at(ms: i64) -> Instant {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i128;
    let left = (i128::from(ms) - now).clamp(0, i128::from(i64::MAX)) as u64;
    Instant::now() + Duration::from_millis(left)
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub id: i64,
    pub kind: MessageKind,
    pub subject: String,
    pub due: Option<Instant>,
}

/// One agent of the list.
#[derive(Clone, Debug)]
pub struct AgentLine {
    pub agent: AgentId,
    pub role: Role,
    /// Its session, when the engine sent it; the display id comes from it.
    pub session: Option<SessionId>,
    pub state: AgentState,
    /// What it is doing now, or its return summary once it stopped.
    pub activity: String,
    pub started: Instant,
    pub ended: Option<Instant>,
    pub pending: Option<Pending>,
}

#[derive(Default)]
pub struct AgentList {
    lines: Vec<AgentLine>,
    /// A row of the list as drawn: an agent, or `+n more` after the last of them.
    selection: Option<usize>,
    messages: Vec<(AgentId, Pending)>,
    /// The run's orchestrators, which share the display-id peer set.
    orchestrators: Vec<Known>,
}

impl AgentList {
    /// Rows drawn, not counting the hint: the agents shown and the `+n more` row.
    fn rows(&self) -> usize {
        self.lines.len().min(MAX_AGENTS) + usize::from(self.lines.len() > MAX_AGENTS)
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Every agent of the run, in the order they started.
    #[allow(dead_code, reason = "the activity panel lists the agents")]
    pub fn items(&self) -> &[AgentLine] {
        &self.lines
    }

    pub fn get(&self, agent: &AgentId) -> Option<&AgentLine> {
        self.lines.iter().find(|l| l.agent == *agent)
    }

    /// The line of `agent`, added as `state` when it is new.
    fn entry(&mut self, agent: &AgentId, role: Role, state: AgentState, session: Option<&SessionId>) -> &mut AgentLine {
        let at = match self.lines.iter().position(|l| l.agent == *agent) {
            Some(at) => at,
            None => {
                self.lines.push(AgentLine {
                    agent: agent.clone(),
                    role,
                    session: None,
                    state,
                    activity: state.label().to_owned(),
                    started: Instant::now(),
                    ended: None,
                    pending: None,
                });
                self.lines.len() - 1
            }
        };
        let line = &mut self.lines[at];
        if let Some(session) = session {
            line.session = Some(session.clone());
        }
        line
    }

    /// Every agent and orchestrator whose session is known.
    fn known(&self) -> Vec<Known> {
        let agents = self
            .lines
            .iter()
            .filter_map(|l| l.session.clone().map(|session| Known { agent: l.agent.clone(), session }));
        agents.chain(self.orchestrators.iter().cloned()).collect()
    }

    /// The one peer set of every display id: the agents' and the orchestrators' sessions.
    pub fn peers(&self) -> Vec<SessionId> {
        let known = self.known();
        peer_sessions(known.iter().map(|k| &k.session), [])
    }

    /// `I-A12F` for a listed agent whose session is known.
    pub fn display_of(&self, agent: &AgentId) -> Option<String> {
        let session = self.get(agent)?.session.as_ref()?;
        Some(display_id(initial_of(label_of(agent)), session, &self.peers()))
    }

    /// Takes in the lifecycle events and the status and tool events of wrapped agents.
    pub fn on_event(&mut self, ev: &Event) {
        match ev {
            Event::AgentMessage { message } => {
                self.messages.retain(|(_, p)| p.id != message.id);
                if message.status == MessageStatus::Open
                    && message.blocking
                    && message.to == "orchestrator"
                {
                    let due = message.due_ms.map(due_at);
                    self.messages.push((
                        message.from.clone(),
                        Pending {
                            id: message.id,
                            kind: message.kind,
                            subject: message.subject.clone(),
                            due,
                        },
                    ));
                    self.messages.sort_by_key(|(_, p)| p.id);
                    self.entry(&message.from, Role::Worker, AgentState::Running, None);
                }
                if let Some(line) = self.lines.iter_mut().find(|l| l.agent == message.from) {
                    line.pending = self
                        .messages
                        .iter()
                        .find(|(a, _)| *a == message.from)
                        .map(|(_, p)| p.clone());
                }
            }
            Event::ReplyDeadline { id, until_ms } => {
                let due = Some(due_at(*until_ms));
                let asked = self.messages.iter_mut().map(|(_, p)| p);
                let shown = self.lines.iter_mut().filter_map(|l| l.pending.as_mut());
                for pending in asked.chain(shown).filter(|p| p.id.to_string() == *id) {
                    pending.due = due;
                }
            }
            Event::SubagentQueued { agent, role, session, .. } => {
                self.entry(agent, *role, AgentState::Queued, session.as_ref());
            }
            Event::Orchestrators { list, .. } => {
                self.orchestrators = list
                    .iter()
                    .map(|o| Known { agent: o.agent.clone(), session: o.session.clone() })
                    .collect();
            }
            Event::SubagentStarted { agent, role, session, .. } => {
                let line = self.entry(agent, *role, AgentState::Running, session.as_ref());
                // a follow-up run starts the line over
                line.state = AgentState::Running;
                line.activity = "started".to_owned();
                line.started = Instant::now();
                line.ended = None;
            }
            Event::SubagentStopped { agent, ok, summary } => {
                let Some(line) = self.lines.iter_mut().find(|l| l.agent == *agent) else {
                    return;
                };
                line.state = match (*ok, summary.as_str()) {
                    (true, _) => AgentState::Done,
                    (false, "interrupted") => AgentState::Interrupted,
                    (false, _) => AgentState::Failed,
                };
                line.activity = summary.lines().next().unwrap_or_default().to_owned();
                line.ended = Some(Instant::now());
            }
            Event::Agent { agent, event } => {
                let doing = match &**event {
                    Event::Status {
                        verb,
                        target,
                        reason,
                        ..
                    } => status_body(verb, target, reason.as_deref()),
                    Event::ToolStarted { tool, target, .. } => tool_action(tool, target),
                    _ => return,
                };
                if let Some(line) = self.lines.iter_mut().find(|l| l.agent == *agent)
                    && line.state.active()
                    && !doing.is_empty()
                {
                    line.activity = doing;
                }
            }
            _ => {}
        }
    }

    /// A new orchestrator prompt drops the finished lines.
    pub fn on_prompt(&mut self) {
        self.lines
            .retain(|l| l.state.active() || l.pending.is_some());
        self.selection = None;
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.messages.clear();
        self.selection = None;
    }

    /// Selects the first row; false when the list is empty.
    pub fn select_first(&mut self) -> bool {
        if self.lines.is_empty() {
            return false;
        }
        self.selection = Some(0);
        true
    }

    pub fn is_selected(&self) -> bool {
        self.selection.is_some()
    }

    /// Leaves the list without choosing.
    pub fn deselect(&mut self) {
        self.selection = None;
    }

    /// Moves up; false (and the list is left) when the first row was selected.
    pub fn up(&mut self) -> bool {
        match self.selection {
            Some(0) | None => {
                self.selection = None;
                false
            }
            Some(i) => {
                self.selection = Some(i - 1);
                true
            }
        }
    }

    pub fn down(&mut self) {
        if let Some(i) = self.selection {
            self.selection = Some((i + 1).min(self.rows().saturating_sub(1)));
        }
    }

    /// The selected agent; `None` when nothing is selected or the `+n more` row is.
    pub fn selected(&self) -> Option<&AgentId> {
        self.selection
            .filter(|i| *i < self.lines.len().min(MAX_AGENTS))
            .map(|i| &self.lines[i].agent)
    }

    pub fn pending_of_selected(&self) -> Option<&Pending> {
        self.selected()
            .and_then(|agent| self.get(agent))
            .and_then(|line| line.pending.as_ref())
    }

    /// Whether the `+n more` row is the selected one.
    pub fn more_selected(&self) -> bool {
        self.selection
            .is_some_and(|i| i >= MAX_AGENTS && i < self.rows())
    }

    /// The rows: at most `MAX_AGENTS`, `+n more`, then the hint while nothing is selected.
    pub fn lines(&self, width: u16, now: Instant) -> Vec<Line> {
        let width = usize::from(width);
        let peers = self.peers();
        let mut rows: Vec<Vec<Span>> = self
            .lines
            .iter()
            .take(MAX_AGENTS)
            .map(|l| row(l, &peers, width, now))
            .collect();
        if self.lines.len() > MAX_AGENTS {
            let more = format!("    +{} more", self.lines.len() - MAX_AGENTS);
            rows.push(clip(vec![Span::new(more, Style::Dim)], width));
        }
        if let Some(i) = self.selection.filter(|i| *i < rows.len()) {
            for span in &mut rows[i] {
                span.style = Style::Reverse;
            }
            if let Some(pending) = self.pending_of_selected() {
                let hint = if pending.kind == MessageKind::Deviation {
                    "    r reply . y approve . n deny . enter to talk"
                } else {
                    "    r reply . enter to talk"
                };
                rows.push(clip(vec![Span::new(hint, Style::Dim)], width));
            }
        } else if !rows.is_empty() {
            let hint = if self.lines.iter().any(|l| l.pending.is_some()) {
                "    a pending question - down to select, r to reply"
            } else {
                HINT
            };
            rows.push(clip(vec![Span::new(hint, Style::Dim)], width));
        }
        rows.into_iter()
            .map(|spans| Line::new(LineKind::Status, spans))
            .collect()
    }
}

/// ` ◐  implementor-1  I-A12F  editing src/a.rs      2m 14s `.
fn row(l: &AgentLine, peers: &[SessionId], width: usize, now: Instant) -> Vec<Span> {
    let name = l.agent.0.as_str();
    let pad = NAME_COLS.saturating_sub(width_of(name));
    let (dot, dot_style, end) = if let Some(pending) = &l.pending {
        let end = pending.due.map_or_else(
            || "no limit".to_owned(),
            |due| {
                let left = due.saturating_duration_since(now);
                let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
                format!("{}:{:02}", seconds / 60, seconds % 60)
            },
        );
        ("?", Style::Agent, end)
    } else {
        match l.state {
            AgentState::Queued => ("\u{25cc}", Style::Dim, "queued".to_owned()),
            AgentState::Running => (
                "\u{25d0}",
                Style::Agent,
                elapsed(now.saturating_duration_since(l.started)),
            ),
            AgentState::Done => ("\u{2713}", Style::Ok, "done".to_owned()),
            AgentState::Failed => ("\u{2717}", Style::Err, "failed".to_owned()),
            AgentState::Interrupted => ("\u{25a0}", Style::Dim, "stopped".to_owned()),
        }
    };
    let activity = l.pending.as_ref().map_or_else(
        || l.activity.clone(),
        |p| {
            let verb = match p.kind {
                MessageKind::Deviation => "wants",
                MessageKind::NeedsOverride => "needs override",
                _ => "asks",
            };
            format!("{verb}: {}", p.subject)
        },
    );
    let mut left = vec![
        Span::plain(" "),
        Span::new(dot, dot_style),
        Span::plain("  "),
        Span::plain(format!("{name}{} ", " ".repeat(pad))),
    ];
    if let Some(session) = &l.session {
        let id = display_id(initial_of(label_of(&l.agent)), session, peers);
        left.push(Span::new(format!("{id}  "), Style::Dim));
    }
    left.push(Span::new(activity, Style::Dim));
    let right = vec![Span::new(end, Style::Dim), Span::plain(" ")];
    spread(left, right, width)
}
