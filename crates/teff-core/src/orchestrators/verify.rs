//! The check that a new orchestrator answers before it takes over.

use std::time::Duration;

use crate::agent::Agent;
use crate::engine::TurnIo;

pub(crate) const PROMPT: &str = "Reply with one line: the next step you will take.";
pub(crate) const TIMEOUT: Duration = Duration::from_secs(120);

/// The first line of a non-empty reply to [`PROMPT`] within [`TIMEOUT`]; else the reason.
pub(crate) async fn verify(agent: &mut Agent, io: &TurnIo) -> Result<String, String> {
    match tokio::time::timeout(TIMEOUT, agent.probe(PROMPT, io)).await {
        Err(_) => Err(format!("no answer within {} s", TIMEOUT.as_secs())),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(text)) => text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "empty reply".to_owned()),
    }
}
