//! Display ids for agents (`W-A12F`), derived from the session id (21/01 fills).

use std::collections::HashMap;
use std::fmt;
use std::sync::{LazyLock, RwLock};

use crate::protocol::{AgentId, SessionId};

/// Hex digits of a display id, and the longer form used when two agents share the short one.
const SHORT: usize = 4;
const LONG: usize = 6;
/// Characters of a stable id's session prefix, before any widening for a clash.
const STABLE: usize = 8;

/// The last `n` characters of a session id, upper case.
fn tail(session: &SessionId, n: usize) -> String {
    let chars: Vec<char> = session.0.chars().collect();
    chars[chars.len().saturating_sub(n)..].iter().flat_map(|c| c.to_uppercase()).collect()
}

// [SOT:agents:display] Display id derivation (S1); the internal `AgentId` stays unchanged.
pub fn display_id(initial: char, session: &SessionId, peers: &[SessionId]) -> String {
    let short = tail(session, SHORT);
    let clash = peers.iter().any(|p| p != session && tail(p, SHORT) == short);
    let hex = if clash { tail(session, LONG) } else { short };
    format!("{}-{hex}", initial.to_ascii_uppercase())
}

/// The stable id `agent:<name>:<prefix>`: the first 8 characters of the session id, longer on a clash.
pub fn stable_id(name: &str, session: &SessionId, peers: &[SessionId]) -> String {
    let len = session.0.len();
    let prefix = |n: usize| -> String { session.0.chars().take(n).collect() };
    let mut n = STABLE.min(len);
    while n < len && peers.iter().any(|p| p != session && p.0.len() >= n && p.0.starts_with(&prefix(n))) {
        n += 1;
    }
    format!("agent:{name}:{}", prefix(n))
}

/// The sessions a display id is checked against: every agent's and every orchestrator's, each once.
pub fn peer_sessions<'a>(
    agents: impl IntoIterator<Item = &'a SessionId>,
    orchestrators: impl IntoIterator<Item = &'a SessionId>,
) -> Vec<SessionId> {
    let mut all: Vec<SessionId> = Vec::new();
    for session in agents.into_iter().chain(orchestrators) {
        if !all.contains(session) {
            all.push(session.clone());
        }
    }
    all
}

/// Initials of agents whose entry sets `id_prefix` or that derive from a base, by label.
static PREFIXES: LazyLock<RwLock<HashMap<String, char>>> = LazyLock::new(Default::default);

/// Records the display initial of an agent label; filled when the agent tables load.
pub fn register_prefix(label: &str, initial: char) {
    PREFIXES.write().unwrap_or_else(|p| p.into_inner()).insert(label.to_string(), initial.to_ascii_uppercase());
}

/// The initial registered for a label, if any.
pub fn registered_prefix(label: &str) -> Option<char> {
    PREFIXES.read().unwrap_or_else(|p| p.into_inner()).get(label).copied()
}

/// The initial for a label: a registered `id_prefix` or base initial first, then orchestrator O, implementor I, worker W, explore E, reviewer R, utility U, else the first letter.
pub fn initial_of(label: &str) -> char {
    if let Some(initial) = registered_prefix(label) {
        return initial;
    }
    match label {
        "orchestrator" => 'O',
        "implementor" => 'I',
        "worker" => 'W',
        "explore" => 'E',
        "reviewer" => 'R',
        "utility" => 'U',
        other => other.chars().next().map_or('A', |c| c.to_ascii_uppercase()),
    }
}

/// Splits `W-A12F` into its initial and hex part.
pub fn parse_display(id: &str) -> Option<(char, String)> {
    let (head, hex) = id.trim().split_once('-')?;
    let mut chars = head.chars();
    let initial = chars.next().filter(|c| c.is_ascii_alphabetic())?;
    if chars.next().is_some() {
        return None;
    }
    hex_part(hex).map(|h| (initial.to_ascii_uppercase(), h))
}

/// Four or six digits (hex in a real session id), upper case.
fn hex_part(text: &str) -> Option<String> {
    let ok = matches!(text.len(), SHORT | LONG) && text.chars().all(|c| c.is_ascii_alphanumeric());
    ok.then(|| text.to_ascii_uppercase())
}

/// An agent the front end or the engine knows: its internal id and its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    pub agent: AgentId,
    pub session: SessionId,
}

/// Why an input named no single agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    None(String),
    /// The six-digit display ids of every agent the four digits matched.
    Ambiguous(Vec<String>),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::None(input) => write!(f, "no agent {input}"),
            ResolveError::Ambiguous(ids) => write!(f, "{} match; use the six digits: {}", ids.len(), ids.join(" or ")),
        }
    }
}

/// The agent an input names: the internal label (`worker-2`), or a display id with or without
/// its initial, four or six digits, any case.
pub fn resolve(input: &str, known: &[Known]) -> Result<Known, ResolveError> {
    let input = input.trim();
    if let Some(k) = known.iter().find(|k| k.agent.0 == input).or_else(|| known.iter().find(|k| k.agent.0.eq_ignore_ascii_case(input))) {
        return Ok(k.clone());
    }
    if let Some(rest) = input.strip_prefix("agent:") {
        let Some((name, hex)) = rest.rsplit_once(':') else { return Err(ResolveError::None(input.to_owned())) };
        if hex.len() < STABLE || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ResolveError::None(input.to_owned()));
        }
        let hits: Vec<&Known> = known
            .iter()
            .filter(|k| super::label_of(&k.agent) == name && k.session.0.len() >= hex.len())
            .filter(|k| k.session.0[..hex.len()].eq_ignore_ascii_case(hex))
            .collect();
        return match hits.as_slice() {
            [] => Err(ResolveError::None(input.to_owned())),
            [one] => Ok((*one).clone()),
            many => Err(ResolveError::Ambiguous(
                many.iter()
                    .map(|k| format!("{}-{}", initial_of(super::label_of(&k.agent)), tail(&k.session, LONG)))
                    .collect(),
            )),
        };
    }
    let (initial, hex) = match parse_display(input) {
        Some((initial, hex)) => (Some(initial), hex),
        None => (None, hex_part(input).ok_or_else(|| ResolveError::None(input.to_owned()))?),
    };
    let hits: Vec<&Known> = known
        .iter()
        .filter(|k| tail(&k.session, hex.len()) == hex)
        .filter(|k| initial.is_none_or(|i| i == initial_of(super::label_of(&k.agent))))
        .collect();
    match hits.as_slice() {
        [] => Err(ResolveError::None(input.to_owned())),
        [one] => Ok((*one).clone()),
        many => Err(ResolveError::Ambiguous(
            many.iter()
                .map(|k| format!("{}-{}", initial_of(super::label_of(&k.agent)), tail(&k.session, LONG)))
                .collect(),
        )),
    }
}
