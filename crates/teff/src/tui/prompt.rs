//! The two prompts: approval (drawn in the live area) and project trust (before a session).

use std::io::{self, BufRead, Write};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::ApprovalDecision;

/// What a key does to a permission question.
#[allow(dead_code, reason = "the full screen answers questions through it")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskKey {
    /// The choice moved to this one of the three.
    Move(usize),
    /// The question is answered.
    Decide(ApprovalDecision),
    /// The key means nothing to the question.
    Ignored,
}

/// The answer a key gives to a permission question; `choice` is the one picked with the arrow keys.
#[allow(dead_code, reason = "the full screen answers questions through it")]
pub fn ask_key(_choice: Option<usize>, key: KeyEvent) -> AskKey {
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return AskKey::Ignored;
    }
    match key.code {
        KeyCode::Char('y' | 'Y') => AskKey::Decide(ApprovalDecision::AllowOnce),
        KeyCode::Char('a' | 'A') => AskKey::Decide(ApprovalDecision::AllowAlways),
        KeyCode::Char('n' | 'N') => AskKey::Decide(ApprovalDecision::Deny),
        _ => AskKey::Ignored,
    }
}

/// The approval question shown in the live area.
pub fn ask_text(action: &str, reason: &str) -> String {
    format!("ask  {action} ({reason})")
}

/// The keys of the approval prompt; `waiting` more requests are queued behind it.
pub fn ask_keys(waiting: usize) -> String {
    let mut keys = "[y] once  [a] always  [n] deny".to_owned();
    if waiting > 0 {
        keys.push_str(&format!("  (+{waiting} waiting)"));
    }
    keys
}

/// Plan 6: lists what the project's `.teff/` adds and asks. Only `y` returns true; anything
/// else, an empty answer and a closed input are No.
pub fn trust_prompt_with(
    out: &mut dyn Write,
    input: &mut dyn BufRead,
    summary: &[String],
) -> io::Result<bool> {
    writeln!(out, "this project's .teff/ adds:")?;
    for line in summary {
        writeln!(out, "  {line}")?;
    }
    write!(out, "trust it? [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(answer.trim() == "y" || answer.trim() == "Y")
}
