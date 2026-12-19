//! Memories placed in a turn's request by the harness, in mode `auto`.

use crate::engine::Shared;
use crate::protocol::SessionId;

/// The fixed line over the placed header lines.
pub const HEADING: &str = "Memory that may apply (memory open <id> for the text):";

/// The text placed after the user's message, or `None`; it runs at every turn, so the stub places nothing.
pub async fn for_turn(shared: &Shared, session: &SessionId, prompt: &str) -> Option<String> {
    let _ = (shared, session, prompt);
    None
}
