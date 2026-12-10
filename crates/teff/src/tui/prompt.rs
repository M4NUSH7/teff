//! The two prompts: approval (drawn in the live area) and project trust (before a session).

use std::io::{self, BufRead, Write};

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
