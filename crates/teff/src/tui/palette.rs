//! The colour rule (ADR 0007): every transcript style maps to theme tokens once (`look`), and
//! that one map is rendered for ratatui (`style`) and for the headless printer (`sgr`) at the
//! terminal's colour depth. Prose, variables, operators and punctuation are never coloured.

use ratatui::style::{Color, Modifier, Style as RStyle};

use super::theme::{self, Depth, Token};
use crate::transcript::{Style, Tok};

/// What a style means in tokens. `mono` is what it falls back to without colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub fg: Option<Token>,
    pub bg: Option<Token>,
    pub bold: bool,
    pub italic: bool,
    /// Always reversed, at every depth.
    pub reverse: bool,
    /// Modifiers used instead of the colours under `NO_COLOR`.
    pub mono: Modifier,
}

fn fg(token: Token) -> Look {
    Look {
        fg: Some(token),
        ..Look::default()
    }
}

/// The syntax token of a code class.
pub fn tok_token(tok: Tok) -> Token {
    match tok {
        Tok::Keyword => Token::SynKeyword,
        Tok::Function => Token::SynFunction,
        Tok::Type => Token::SynType,
        Tok::String => Token::SynString,
        Tok::Number => Token::SynNumber,
        Tok::Comment => Token::SynComment,
        Tok::Attribute => Token::SynAttribute,
        Tok::Property => Token::SynProperty,
    }
}

fn on(bg: Token, tok: Option<Tok>) -> Look {
    Look {
        fg: tok.map(tok_token),
        bg: Some(bg),
        italic: tok == Some(Tok::Comment),
        ..Look::default()
    }
}

/// The tokens of every style.
pub fn look(style: Style) -> Look {
    match style {
        Style::Plain | Style::Code(Some(_)) | Style::CodeText => Look::default(),
        Style::Bold => Look {
            bold: true,
            ..Look::default()
        },
        Style::Dim => Look {
            mono: Modifier::DIM,
            ..fg(Token::Dim)
        },
        Style::Faint => Look {
            mono: Modifier::DIM,
            ..fg(Token::Faint)
        },
        Style::Reverse => Look {
            reverse: true,
            ..Look::default()
        },
        Style::Ctx(category) => {
            use teff_core::protocol::ContextCategory as C;
            Look { mono: Modifier::BOLD, ..fg(match category {
                C::System => Token::Dim, C::Tools => Token::CtxTools,
                C::Instructions => Token::Path, C::Vocabulary => Token::Ok,
                C::Memory => Token::Warn, C::Messages => Token::Agent, C::ToolResults => Token::SynNumber,
            }) }
        },
        Style::Primary => fg(Token::Primary),
        Style::Shell => Look {
            mono: Modifier::BOLD,
            ..fg(Token::Shell)
        },
        Style::Path => Look {
            mono: Modifier::UNDERLINED,
            ..fg(Token::Path)
        },
        Style::Ok | Style::ModeManual => fg(Token::Ok),
        Style::Warn | Style::ModeAuto => fg(Token::Warn),
        Style::Err => Look {
            mono: Modifier::BOLD,
            ..fg(Token::Err)
        },
        Style::Error => Look {
            bold: true,
            ..fg(Token::Err)
        },
        Style::Agent => fg(Token::Agent),
        Style::AgentBright | Style::Phase => Look {
            bold: true,
            ..fg(Token::Agent)
        },
        Style::Code(None) => fg(Token::SynFunction),
        Style::Tok(t) => Look {
            italic: t == Tok::Comment,
            ..fg(tok_token(t))
        },
        Style::Added(t) => on(Token::DiffAddBg, t),
        Style::Removed(t) => on(Token::DiffDelBg, t),
        Style::AddedSpan(t) => Look {
            mono: Modifier::REVERSED,
            ..on(Token::DiffAddHi, t)
        },
        Style::RemovedSpan(t) => Look {
            mono: Modifier::REVERSED,
            ..on(Token::DiffDelHi, t)
        },
        Style::GutterAdded => Look {
            fg: Some(Token::Ok),
            ..on(Token::DiffAddBg, None)
        },
        Style::GutterRemoved => Look {
            fg: Some(Token::Err),
            ..on(Token::DiffDelBg, None)
        },
        Style::LineNoAdded => Look {
            fg: Some(Token::Dim),
            mono: Modifier::DIM,
            ..on(Token::DiffAddBg, None)
        },
        Style::LineNoRemoved => Look {
            fg: Some(Token::Dim),
            mono: Modifier::DIM,
            ..on(Token::DiffDelBg, None)
        },
        Style::ModeYolo => Look {
            fg: Some(Token::OnColour),
            bg: Some(Token::Err),
            bold: true,
            mono: Modifier::REVERSED,
            ..Look::default()
        },
        Style::LogoA => fg(Token::Logo1),
        Style::LogoB => fg(Token::Logo4),
        Style::LogoC => fg(Token::Logo6),
    }
}

/// The background colour of a surface token at `depth`: the colour at truecolor and 256 colours,
/// black for `Ground` at 16 colours, nothing for the other surfaces there and at no colour.
#[allow(dead_code, reason = "the screens of the refresh read the surfaces")]
pub fn surface_at(token: Token, depth: Depth) -> Option<Color> {
    match depth {
        Depth::TrueColor | Depth::Ansi256 => theme::color_at(token, depth, false),
        Depth::Ansi16 if token == Token::Ground => Some(Color::Black),
        Depth::Ansi16 | Depth::None => None,
    }
}

/// The background colour of a surface token at this terminal's depth.
#[allow(dead_code, reason = "the screens of the refresh read the surfaces")]
pub fn surface(token: Token) -> Option<Color> {
    surface_at(token, theme::depth())
}

/// The style of a selected row at `depth`: the `Select` background, else reversed.
#[allow(dead_code, reason = "the screens of the refresh read the surfaces")]
pub fn selected_at(depth: Depth) -> RStyle {
    match surface_at(Token::Select, depth) {
        Some(bg) => RStyle::default().bg(bg),
        None => RStyle::default().add_modifier(Modifier::REVERSED),
    }
}

/// The style of a selected row at this terminal's depth.
#[allow(dead_code, reason = "the screens of the refresh read the surfaces")]
pub fn selected() -> RStyle {
    selected_at(theme::depth())
}

/// True for the styles that may carry a colour at some depth.
#[cfg(test)]
pub fn colored(style: Style) -> bool {
    let l = look(style);
    l.fg.is_some_and(|t| t != Token::Text) || l.bg.is_some()
}

/// The diff styles on a 16-colour terminal, whose nearest backgrounds are black: the line's
/// text takes `ok`/`err` instead, changed words are reversed.
fn diff_at_16(style: Style) -> Option<(Token, bool)> {
    match style {
        Style::Added(_) | Style::GutterAdded => Some((Token::Ok, false)),
        Style::Removed(_) | Style::GutterRemoved => Some((Token::Err, false)),
        Style::AddedSpan(_) => Some((Token::Ok, true)),
        Style::RemovedSpan(_) => Some((Token::Err, true)),
        Style::LineNoAdded | Style::LineNoRemoved => Some((Token::Dim, false)),
        _ => None,
    }
}

/// Colours and modifiers of `style` at `depth`.
pub fn resolve(style: Style, depth: Depth) -> (Option<Color>, Option<Color>, Modifier) {
    let l = look(style);
    let mut m = Modifier::empty();
    if l.bold {
        m |= Modifier::BOLD;
    }
    if l.reverse {
        m |= Modifier::REVERSED;
    }
    if depth == Depth::None {
        return (None, None, m | l.mono);
    }
    if depth == Depth::Ansi16 && matches!(style, Style::Ctx(_)) {
        return (
            l.fg.map(|token| theme::nearest_16(theme::rgb(token), true)),
            None,
            m,
        );
    }
    if depth == Depth::Ansi16
        && let Some((token, reverse)) = diff_at_16(style)
    {
        if reverse {
            m |= Modifier::REVERSED;
        }
        return (theme::color_at(token, depth, true), None, m);
    }
    if l.italic {
        m |= Modifier::ITALIC;
    }
    let fg = l.fg.and_then(|t| theme::color_at(t, depth, true));
    let bg = l.bg.and_then(|t| theme::color_at(t, depth, false));
    (fg, bg, m)
}

/// The ratatui style of a transcript style at `depth`.
pub fn style_at(style: Style, depth: Depth) -> RStyle {
    let (fg, bg, m) = resolve(style, depth);
    let mut s = RStyle::default().add_modifier(m);
    if let Some(c) = fg {
        s = s.fg(c);
    }
    if let Some(c) = bg {
        s = s.bg(c);
    }
    s
}

/// The ratatui style of a transcript style at this terminal's depth.
pub fn style(style: Style) -> RStyle {
    style_at(style, theme::depth())
}

/// A session strip box: the `ModeYolo` ink, not bold, on the colour `boxed` names; reversed without colour.
pub fn strip_box(boxed: Style) -> RStyle {
    let fill = if matches!(boxed, Style::ModeYolo) { style(boxed).bg } else { style(boxed).fg };
    match (style(Style::ModeYolo).fg, fill) {
        (Some(ink), Some(bg)) => RStyle::default().fg(ink).bg(bg),
        _ => RStyle::default().add_modifier(Modifier::REVERSED),
    }
}

/// The shade behind an agent message's text at `depth` (`msg.agent.bg`); none without colour.
pub fn agent_bg_at(depth: Depth) -> Option<Color> {
    theme::color_at(Token::MsgAgentBg, depth, false)
}

/// The agent message shade at this terminal's depth.
pub fn agent_bg() -> Option<Color> {
    agent_bg_at(theme::depth())
}

/// The ANSI escape sequence that starts a style at `depth`; empty when it sets nothing.
pub fn sgr_at(style: Style, depth: Depth) -> String {
    let (fg, bg, m) = resolve(style, depth);
    let mut codes: Vec<String> = Vec::new();
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
    ] {
        if m.contains(flag) {
            codes.push(code.to_owned());
        }
    }
    if let Some(c) = fg {
        codes.push(theme::sgr_color(c, true));
    }
    if let Some(c) = bg {
        codes.push(theme::sgr_color(c, false));
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

/// The ANSI escape sequence of a style at this terminal's depth.
pub fn sgr(style: Style) -> String {
    sgr_at(style, theme::depth())
}
