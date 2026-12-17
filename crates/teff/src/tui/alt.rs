//! The alternate screen: enter, leave, restore on a panic, and the exit print of the transcript.

#![allow(dead_code, reason = "called by the full-screen loop")]

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line as RLine;

use super::theme;

/// `ESC [ ? 1 0 4 9 h`.
pub const ENTER: &[u8] = b"\x1b[?1049h";
/// `ESC [ ? 1 0 4 9 l`.
pub const LEAVE: &[u8] = b"\x1b[?1049l";

/// `ESC [ ? 1 0 0 0 h ESC [ ? 1 0 0 6 h`: button reports (the wheel included) in the SGR form, no motion.
pub const MOUSE_ON: &[u8] = b"\x1b[?1000h\x1b[?1006h";
/// `ESC [ ? 1 0 0 6 l ESC [ ? 1 0 0 0 l`.
pub const MOUSE_OFF: &[u8] = b"\x1b[?1006l\x1b[?1000l";
/// False turns the mouse wheel off everywhere: `mouse_on` then writes nothing.
pub const WHEEL: bool = true;

/// Set by `enter`, cleared by the `leave` that writes.
static ENTERED: AtomicBool = AtomicBool::new(false);
/// Set by `mouse_on`, cleared by the `mouse_off_to` that writes.
static MOUSE: AtomicBool = AtomicBool::new(false);

// [SOT:tui:alt] marks the screen entered, then writes ENTER once; false when `ansi` is false
pub fn enter(out: &mut impl Write, ansi: bool) -> io::Result<bool> {
    if !ansi {
        return Ok(false);
    }
    // Marked first: a failed write or flush may still have switched screens.
    if !ENTERED.swap(true, Ordering::SeqCst) {
        out.write_all(ENTER)?;
        out.flush()?;
    }
    Ok(true)
}

/// Writes `LEAVE` once per `enter`.
pub fn leave(out: &mut impl Write, ansi: bool) -> io::Result<()> {
    if ansi {
        leave_to(out)?;
    }
    Ok(())
}

/// The writer-taking form `restore` calls: writes `LEAVE` if the screen is entered, then clears the mark.
pub fn leave_to(out: &mut impl Write) -> io::Result<()> {
    if !ENTERED.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    out.write_all(LEAVE)?;
    out.flush()
}

/// Turns the wheel reports on, once; nothing when `WHEEL` is false.
pub fn mouse_on(out: &mut impl Write) -> io::Result<()> {
    if WHEEL && !MOUSE.swap(true, Ordering::SeqCst) {
        out.write_all(MOUSE_ON)?;
        out.flush()?;
        console_mouse(true);
    }
    Ok(())
}

/// Turns the wheel reports off if they are on, then clears the mark.
pub fn mouse_off_to(out: &mut impl Write) -> io::Result<()> {
    if !MOUSE.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    console_mouse(false);
    out.write_all(MOUSE_OFF)?;
    out.flush()
}

/// A Windows console reports the wheel only in its mouse input mode; crossterm sets it without writing bytes.
#[cfg(windows)]
fn console_mouse(on: bool) {
    use crossterm::Command;
    let _ = if on { crossterm::event::EnableMouseCapture.execute_winapi() } else { crossterm::event::DisableMouseCapture.execute_winapi() };
}

#[cfg(not(windows))]
fn console_mouse(_on: bool) {}

/// The wheel reports off, then the alternate screen left; safe in a panic hook and in the guard.
pub fn restore() {
    let mut out = io::stdout();
    let _ = mouse_off_to(&mut out);
    let _ = leave_to(&mut out);
}

// [SOT:tui:exit-print] the rows to the normal screen, in order, with SGR only and no cursor movement
pub fn print_rows(out: &mut impl Write, rows: &[RLine<'static>], color: bool) -> io::Result<()> {
    for row in rows {
        let mut previous = None;
        for span in &row.spans {
            if color && previous != Some(span.style) {
                if previous.is_some() {
                    out.write_all(b"\x1b[0m")?;
                }
                out.write_all(sgr(&span.style).as_bytes())?;
                previous = Some(span.style);
            }
            out.write_all(span.content.as_bytes())?;
        }
        if color {
            out.write_all(b"\x1b[0m")?;
        }
        out.write_all(b"\r\n")?;
    }
    Ok(())
}

/// What follows the last printed row: nothing.
pub fn trailer(_rows_printed: usize) -> String {
    String::new()
}

/// The SGR parameters of a style, in the order foreground, background, modifiers.
fn sgr(style: &Style) -> String {
    let mut codes: Vec<String> = Vec::new();
    if let Some(fg) = style.fg.filter(|c| *c != Color::Reset) {
        codes.push(theme::sgr_color(fg, true));
    }
    if let Some(bg) = style.bg.filter(|c| *c != Color::Reset) {
        codes.push(theme::sgr_color(bg, false));
    }
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
    ] {
        if style.add_modifier.contains(flag) {
            codes.push(code.to_owned());
        }
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}
