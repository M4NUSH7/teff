//! The two prompts: approval (drawn in the live area) and project trust (before a session).

use std::io::{self, BufRead, Write};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{ApprovalDecision, Event};

use super::app::App;
use super::input::Input;

/// Puts pasted text into the prompt, with one kind of line end.
pub fn paste(input: &mut Input, text: &str) {
    input.insert_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
}

/// What the model's window has room for, from the events the screen sees.
// [SOT:tui:chip-reader] opens the text of a pasted chip; true when it took the key
pub fn open_chip(_app: &mut App) -> bool {
    false
}

#[derive(Debug, Default)]
pub struct Room;

impl Room {
    pub fn observe(&mut self, _event: &Event) {}

    /// The sentence that refuses a message the window has no room for.
    pub fn refusal(&self, _text: &str) -> Option<String> {
        None
    }
}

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

/// The three answers of a permission question, in the order the choices are drawn.
const DECISIONS: [ApprovalDecision; 3] = [ApprovalDecision::AllowOnce, ApprovalDecision::AllowAlways, ApprovalDecision::Deny];

/// The answer a key gives to a permission question; `choice` is the one picked with the arrow keys.
#[allow(dead_code, reason = "the full screen answers questions through it")]
pub fn ask_key(choice: Option<usize>, key: KeyEvent) -> AskKey {
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return AskKey::Ignored;
    }
    let last = DECISIONS.len() - 1;
    match key.code {
        KeyCode::Char('y' | 'Y') => AskKey::Decide(ApprovalDecision::AllowOnce),
        KeyCode::Char('a' | 'A') => AskKey::Decide(ApprovalDecision::AllowAlways),
        KeyCode::Char('n' | 'N') => AskKey::Decide(ApprovalDecision::Deny),
        KeyCode::Left => AskKey::Move(choice.map_or(last, |i| if i == 0 { last } else { i - 1 })),
        KeyCode::Right => AskKey::Move(choice.map_or(0, |i| if i >= last { 0 } else { i + 1 })),
        KeyCode::Enter => choice.and_then(|i| DECISIONS.get(i)).map_or(AskKey::Ignored, |d| AskKey::Decide(*d)),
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
