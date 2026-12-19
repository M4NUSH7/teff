//! The two prompts: approval (drawn in the live area) and project trust (before a session).

use std::io::{self, BufRead, Write};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{ApprovalDecision, ContextCategory, Event, TextKind};
use teff_core::tokens;

use super::app::App;
use super::input::Input;
use super::prompt_box::Question;
use super::theme::Token;
use super::view;

/// A paste longer than this many lines becomes one chip.
const CHIP_LINES: usize = 8;
/// A paste longer than this many characters becomes one chip.
const CHIP_CHARS: usize = 2000;
/// The title of the reader a chip opens.
pub const READER_TITLE: &str = "Pasted text";

/// `n` with a comma between each group of three digits.
fn commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// [SOT:tui:paste-chip] a long paste stands as one chip over its whole text
/// Puts pasted text into the prompt, with one kind of line end; a long paste becomes one chip.
pub fn paste(input: &mut Input, text: &str) {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines = text.split('\n').count();
    let chars = text.chars().count();
    if lines > CHIP_LINES || chars > CHIP_CHARS {
        let token = format!("[pasted {} characters, {} lines]", commas(chars), commas(lines));
        input.insert_chip(token, text);
    } else {
        input.insert_str(&text);
    }
}

// [SOT:tui:chip-reader] opens the text of a pasted chip; true when it took the key
pub fn open_chip(app: &mut App) -> bool {
    let Some(text) = app.input.chip_text() else {
        return false;
    };
    app.asking = Some(Question {
        title: READER_TITLE.to_owned(),
        subject: text,
        reason: String::new(),
        buttons: vec![('q', "Close".to_owned())],
        due: None,
        accent: Token::Dim,
    });
    true
}

/// What the model's window has room for, from the events the screen sees.
#[derive(Debug, Default)]
pub struct Room {
    model: String,
    window: u64,
    system: u64,
    /// A model pick was sent and its answer has not come.
    picking: bool,
}

impl Room {
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::ContextReport { report } => {
                self.model.clone_from(&report.model);
                self.window = report.window;
                self.system = report
                    .rows
                    .iter()
                    .filter(|row| row.category == ContextCategory::System)
                    .map(|row| row.tokens)
                    .fold(0u64, u64::saturating_add);
            }
            // another model may answer from here on, so the old window says nothing
            Event::SessionStarted { .. } | Event::OrchestratorSwitched { .. } => self.window = 0,
            Event::Error { .. } | Event::Text { kind: TextKind::Error, .. } => self.picking = false,
            Event::Text { kind: TextKind::Finding, .. } if std::mem::take(&mut self.picking) => self.window = 0,
            _ => {}
        }
    }

    /// A model pick goes to the engine: an answer that is not an error forgets the window.
    pub fn picking(&mut self) {
        self.picking = true;
    }

    /// The sentence that refuses a message the window has no room for.
    pub fn refusal(&self, text: &str) -> Option<String> {
        if self.window == 0 {
            return None;
        }
        let room = self.window.saturating_sub(self.system);
        let used = tokens::count(text) as u64;
        if used <= room {
            return None;
        }
        Some(format!(
            "This message is too long for {}: about {} tokens, the window has room for {}. Next: shorten it, or /model.",
            self.model,
            view::tokens(used),
            view::tokens(room)
        ))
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
