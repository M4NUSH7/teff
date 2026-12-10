//! Local syntax colouring, shared by streamed and finished code.
pub(crate) mod grammars;
pub(crate) mod lexer;
pub(crate) mod stream;

pub use stream::{Stream, highlight};

use crate::transcript::{Span, Style};

fn push(line: &mut Vec<Span>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    match line.last_mut() {
        Some(last) if last.style == style => last.text.push_str(text),
        _ => line.push(Span::new(text, style)),
    }
}
