//! Frozen tests of the alternate screen module: the enter and leave bytes and the exit print.

use std::sync::{Mutex, MutexGuard};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as RLine, Span as RSpan};

use crate::tui::alt;

/// `enter` and `leave` share one process-wide flag, so the tests that touch it run one at a time.
static FLAG: Mutex<()> = Mutex::new(());

/// Takes the lock and clears the flag.
fn exclusive() -> MutexGuard<'static, ()> {
    let guard = FLAG.lock().unwrap_or_else(|e| e.into_inner());
    alt::leave_to(&mut Vec::new()).unwrap();
    guard
}

fn row(text: &str, style: Style) -> RLine<'static> {
    RLine::from(vec![RSpan::styled(text.to_owned(), style)])
}

fn printed(rows: &[RLine<'static>], color: bool) -> Vec<u8> {
    let mut out = Vec::new();
    alt::print_rows(&mut out, rows, color).unwrap();
    out
}

#[test]
fn enter_writes_the_sequence_once() {
    let _lock = exclusive();
    let mut out = Vec::new();
    assert!(alt::enter(&mut out, true).unwrap());
    assert_eq!(out, b"\x1b[?1049h");
    assert_eq!(out, alt::ENTER);
    alt::leave_to(&mut Vec::new()).unwrap();
    let mut none = Vec::new();
    assert!(!alt::enter(&mut none, false).unwrap());
    assert!(none.is_empty());
}

#[test]
fn leave_writes_once_per_enter() {
    let _lock = exclusive();
    alt::enter(&mut Vec::new(), true).unwrap();
    let mut out = Vec::new();
    alt::leave(&mut out, true).unwrap();
    alt::leave(&mut out, true).unwrap();
    assert_eq!(out, b"\x1b[?1049l");
    assert_eq!(out, alt::LEAVE);
    let mut idle = Vec::new();
    alt::leave(&mut idle, true).unwrap();
    assert!(idle.is_empty(), "a leave with no enter writes nothing");
}

#[test]
fn restore_after_enter_leaves() {
    let _lock = exclusive();
    alt::enter(&mut Vec::new(), true).unwrap();
    let mut out = Vec::new();
    alt::leave_to(&mut out).unwrap();
    assert_eq!(out, alt::LEAVE);
    let mut again = Vec::new();
    alt::leave_to(&mut again).unwrap();
    assert!(again.is_empty(), "the flag is cleared");
}

#[test]
fn print_rows_plain_is_text_and_crlf() {
    let rows = [RLine::from("ab"), RLine::from("")];
    assert_eq!(printed(&rows, false), b"ab\r\n\r\n");
    let styled = [row("ab", Style::new().fg(Color::Red).add_modifier(Modifier::BOLD))];
    assert_eq!(printed(&styled, false), b"ab\r\n");
}

#[test]
fn print_rows_never_moves_the_cursor() {
    let rows = [
        row("red", Style::new().fg(Color::Red)),
        row("bold on blue", Style::new().bg(Color::Blue).add_modifier(Modifier::BOLD)),
        row("rgb", Style::new().fg(Color::Rgb(9, 8, 7)).add_modifier(Modifier::UNDERLINED)),
    ];
    for color in [true, false] {
        let out = printed(&rows, color);
        let mut i = 0;
        while i < out.len() {
            if out[i] == 0x1b {
                assert_eq!(out.get(i + 1), Some(&b'['), "an escape that is not a CSI");
                i += 2;
                while out.get(i).is_some_and(|b| (0x30..=0x3f).contains(b)) {
                    i += 1;
                }
                assert_eq!(out.get(i), Some(&b'm'), "a CSI sequence that is not SGR");
            }
            i += 1;
        }
    }
}

#[test]
fn sgr_table_is_exact() {
    let style = Style::new()
        .fg(Color::Red)
        .bg(Color::Rgb(1, 2, 3))
        .add_modifier(Modifier::BOLD);
    assert_eq!(printed(&[row("x", style)], true), b"\x1b[31;48;2;1;2;3;1mx\x1b[0m\r\n");
    let colours = [
        (Color::Black, 30),
        (Color::Red, 31),
        (Color::Green, 32),
        (Color::Yellow, 33),
        (Color::Blue, 34),
        (Color::Magenta, 35),
        (Color::Cyan, 36),
        (Color::Gray, 37),
        (Color::DarkGray, 90),
        (Color::LightRed, 91),
        (Color::LightGreen, 92),
        (Color::LightYellow, 93),
        (Color::LightBlue, 94),
        (Color::LightMagenta, 95),
        (Color::LightCyan, 96),
        (Color::White, 97),
    ];
    for (colour, code) in colours {
        let fg = printed(&[row("x", Style::new().fg(colour))], true);
        assert_eq!(fg, format!("\x1b[{code}mx\x1b[0m\r\n").into_bytes(), "{colour:?} as fg");
        let bg = printed(&[row("x", Style::new().bg(colour))], true);
        assert_eq!(bg, format!("\x1b[{}mx\x1b[0m\r\n", code + 10).into_bytes(), "{colour:?} as bg");
    }
    assert_eq!(printed(&[row("x", Style::new().fg(Color::Indexed(200)))], true), b"\x1b[38;5;200mx\x1b[0m\r\n");
    assert_eq!(printed(&[row("x", Style::new().bg(Color::Indexed(7)))], true), b"\x1b[48;5;7mx\x1b[0m\r\n");
    assert_eq!(printed(&[row("x", Style::new().fg(Color::Rgb(1, 2, 3)))], true), b"\x1b[38;2;1;2;3mx\x1b[0m\r\n");
    for (modifier, code) in [
        (Modifier::BOLD, 1),
        (Modifier::DIM, 2),
        (Modifier::ITALIC, 3),
        (Modifier::UNDERLINED, 4),
        (Modifier::REVERSED, 7),
    ] {
        let out = printed(&[row("x", Style::new().add_modifier(modifier))], true);
        assert_eq!(out, format!("\x1b[{code}mx\x1b[0m\r\n").into_bytes(), "{modifier:?}");
    }
}

#[test]
fn no_scrollback_erase_is_ever_written() {
    let _lock = exclusive();
    let erase: &[u8] = b"\x1b[3J";
    let has = |out: &[u8]| out.windows(erase.len()).any(|w| w == erase);
    let rows = [
        row("one", Style::new().fg(Color::Green)),
        RLine::from(""),
        row("two", Style::new().bg(Color::Rgb(4, 5, 6)).add_modifier(Modifier::REVERSED)),
    ];
    let mut entered = Vec::new();
    alt::enter(&mut entered, true).unwrap();
    let mut left = Vec::new();
    alt::leave(&mut left, true).unwrap();
    alt::enter(&mut Vec::new(), true).unwrap();
    let mut left_to = Vec::new();
    alt::leave_to(&mut left_to).unwrap();
    for out in [entered, left, left_to, printed(&rows, true), printed(&rows, false)] {
        assert!(!out.is_empty() && !has(&out), "{out:?}");
    }
    assert!(alt::trailer(rows.len()).is_empty());
}
