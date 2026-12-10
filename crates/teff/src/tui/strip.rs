//! The session strip: one row above the input box that lists the run's orchestrators.
//! Pure: the list in, a line out. The view paints the badge styles (see [`badge`]).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use teff_core::protocol::{AgentId, OrchestratorInfo, OrchestratorState, SessionId};
use teff_core::subagents::display::{display_id, peer_sessions};

use crate::transcript::{Line, LineKind, Span, Style};

/// The marker before the current box; the box after it is drawn bold.
pub const CURRENT: &str = "\u{203a} ";

/// What paints a state's box: `ModeManual` is black on `ok`, `ModeAuto` black on `warn`,
/// `ModeYolo` black on `err`, `Dim` is dim; the view maps the first two to a background.
pub fn badge(state: OrchestratorState) -> Style {
    match state {
        OrchestratorState::Working => Style::ModeManual,
        OrchestratorState::Verifying | OrchestratorState::HandingOff => Style::ModeAuto,
        OrchestratorState::Stopped => Style::ModeYolo,
        OrchestratorState::Expired => Style::Dim,
    }
}

/// Whole minutes (rounded up) from `now` to the slot's expiry, when it has one.
fn minutes_left(info: &OrchestratorInfo, now: SystemTime) -> Option<u64> {
    let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    let at = secs(teff_provider::error::parse_rfc3339(info.expires.as_deref()?)?);
    Some(at.saturating_sub(secs(now)).div_ceil(60))
}

/// The box text: the number, the state, then the display id (`O-A12F`).
fn label(info: &OrchestratorInfo, id: &str, now: SystemTime) -> String {
    match info.state {
        OrchestratorState::Working => format!(" {} working {id} ", info.n),
        OrchestratorState::Verifying => format!(" {} verifying {id} ", info.n),
        OrchestratorState::HandingOff => format!(" {} handing off {id} ", info.n),
        OrchestratorState::Stopped => match minutes_left(info, now) {
            Some(m) => format!(" {} stopped \u{b7} {m}m {id} ", info.n),
            None => format!(" {} stopped {id} ", info.n),
        },
        OrchestratorState::Expired => format!("[{} expired {id}]", info.n),
    }
}

fn boxed(info: &OrchestratorInfo, peers: &[SessionId], current: bool, now: SystemTime) -> Vec<Span> {
    let mut spans = Vec::new();
    if current {
        spans.push(Span::new(CURRENT, Style::Primary));
    }
    let id = display_id('O', &info.session, peers);
    spans.push(Span::new(label(info, &id, now), badge(info.state)));
    spans
}

fn columns(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.text.chars().count()).sum()
}

/// The strip for `width` columns at time `now`; `None` with fewer than two orchestrators.
#[cfg(test)]
pub fn line_at(list: &[OrchestratorInfo], current: &AgentId, width: u16, now: SystemTime) -> Option<Line> {
    line_with(list, current, width, now, &[])
}

/// [`line_at`] with the agents' sessions, so a clash is judged over the same peers as the agent list and `/agents`.
pub fn line_with(list: &[OrchestratorInfo], current: &AgentId, width: u16, now: SystemTime, agents: &[SessionId]) -> Option<Line> {
    if list.len() < 2 {
        return None;
    }
    let peers = peer_sessions(agents, list.iter().map(|i| &i.session));
    let mut spans: Vec<Span> = Vec::new();
    for info in list {
        if !spans.is_empty() {
            spans.push(Span::plain(" "));
        }
        spans.extend(boxed(info, &peers, info.agent == *current, now));
    }
    if columns(&spans) > usize::from(width) {
        spans = list
            .iter()
            .find(|i| i.agent == *current)
            .map(|i| boxed(i, &peers, true, now))
            .unwrap_or_default();
        spans.push(Span::plain(format!(" +{}", list.len() - 1)));
    }
    Some(Line::new(LineKind::Status, spans))
}

