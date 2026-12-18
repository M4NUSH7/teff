//! The colour tokens (ADR 0007): one table for a pure-black terminal, and how a token becomes a
//! terminal colour at the depth the terminal supports. This is the only file that names RGB
//! values or palette indices.

use std::sync::OnceLock;

use ratatui::style::Color;

/// A named colour of the theme.
#[allow(dead_code, reason = "the surface and logo tokens are drawn by the screens of the refresh")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Token {
    /// Prose and plain text: the terminal's own foreground, never set (listed for the table).
    Text,
    Dim,
    Faint,
    Primary,
    Path,
    Ok,
    Warn,
    Err,
    Agent,
    SynKeyword,
    SynFunction,
    SynType,
    SynString,
    SynNumber,
    SynComment,
    SynAttribute,
    SynProperty,
    DiffAddBg,
    DiffDelBg,
    DiffAddHi,
    DiffDelHi,
    /// The ink on a coloured background (yolo: black on `err`).
    OnColour,
    /// The shade behind the agent's message text (ADR 0008 A.3).
    MsgAgentBg,
    CtxTools,
    /// The shell look: the input frame and marker of a `!` command and its output rule.
    Shell,
    /// The whole screen.
    Ground,
    /// Overlays, shell blocks and the `/` list.
    Panel,
    /// The prompt, your messages and the activity panel.
    Raised,
    /// The selected row and the chosen button.
    Select,
    /// Thin separators.
    Line,
    /// The edge of the logo.
    LogoShade,
    /// The six rows of the logo, light to dark.
    Logo1,
    Logo2,
    Logo3,
    Logo4,
    Logo5,
    Logo6,
}

#[cfg(test)]
pub const ALL: [Token; 37] = [
    Token::Text,
    Token::Dim,
    Token::Faint,
    Token::Primary,
    Token::Path,
    Token::Ok,
    Token::Warn,
    Token::Err,
    Token::Agent,
    Token::SynKeyword,
    Token::SynFunction,
    Token::SynType,
    Token::SynString,
    Token::SynNumber,
    Token::SynComment,
    Token::SynAttribute,
    Token::SynProperty,
    Token::DiffAddBg,
    Token::DiffDelBg,
    Token::DiffAddHi,
    Token::DiffDelHi,
    Token::OnColour,
    Token::MsgAgentBg,
    Token::CtxTools,
    Token::Shell,
    Token::Ground,
    Token::Panel,
    Token::Raised,
    Token::Select,
    Token::Line,
    Token::LogoShade,
    Token::Logo1,
    Token::Logo2,
    Token::Logo3,
    Token::Logo4,
    Token::Logo5,
    Token::Logo6,
];

/// The token table: truecolor values.
pub fn rgb(token: Token) -> (u8, u8, u8) {
    match token {
        Token::Text => (0xec, 0xec, 0xec),
        Token::Dim => (0x8b, 0x8f, 0x98),
        Token::Faint => (0x3a, 0x3d, 0x44),
        Token::Primary => (0xff, 0xff, 0xff),
        Token::Path => (0x1f, 0xd5, 0xf0),
        Token::Ok => (0x2e, 0xe6, 0x6b),
        Token::Warn => (0xff, 0xd2, 0x3f),
        Token::Err => (0xff, 0x4d, 0x5e),
        Token::Agent => (0xb3, 0x8c, 0xff),
        Token::SynKeyword => (0xff, 0x6a, 0xc1),
        Token::SynFunction => (0x57, 0xc7, 0xff),
        Token::SynType => (0x9a, 0xed, 0xfe),
        Token::SynString => (0x5a, 0xf7, 0x8e),
        Token::SynNumber => (0xff, 0x9f, 0x43),
        Token::SynComment => (0x73, 0x7a, 0x87),
        Token::SynAttribute => (0xc3, 0xa6, 0xff),
        Token::SynProperty => (0xff, 0xe0, 0x8a),
        Token::DiffAddBg => (0x08, 0x36, 0x1a),
        Token::DiffDelBg => (0x45, 0x07, 0x0f),
        Token::DiffAddHi => (0x0f, 0x7a, 0x36),
        Token::DiffDelHi => (0x9a, 0x14, 0x27),
        Token::OnColour => (0x00, 0x00, 0x00),
        Token::MsgAgentBg => (0x14, 0x15, 0x19),
        Token::CtxTools => (0x3d, 0x7c, 0xff),
        Token::Shell => (0xd0, 0x70, 0xe8),
        Token::Ground => (0x00, 0x00, 0x00),
        Token::Panel => (0x0f, 0x10, 0x13),
        Token::Raised => (0x17, 0x18, 0x1c),
        Token::Select => (0x0b, 0x2a, 0x31),
        Token::Line => (0x2b, 0x2d, 0x33),
        Token::LogoShade => (0x2a, 0x2c, 0x33),
        Token::Logo1 => (0xff, 0xff, 0xff),
        Token::Logo2 => (0xf0, 0xf0, 0xf0),
        Token::Logo3 => (0xda, 0xda, 0xda),
        Token::Logo4 => (0xc0, 0xc0, 0xc0),
        Token::Logo5 => (0xa8, 0xa8, 0xa8),
        Token::Logo6 => (0x94, 0x94, 0x94),
    }
}

/// How many colours the terminal shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Depth {
    TrueColor,
    Ansi256,
    Ansi16,
    /// `NO_COLOR`: bold, dim and reverse only.
    None,
}

#[cfg(test)]
pub const DEPTHS: [Depth; 4] = [Depth::TrueColor, Depth::Ansi256, Depth::Ansi16, Depth::None];

impl Depth {
    /// The depth an environment asks for: `NO_COLOR` (non-empty) wins; `COLORTERM` of
    /// `truecolor`/`24bit` (or Windows Terminal's `WT_SESSION`) gives truecolor; a `TERM`
    /// without `256` gives 16 colours (`dumb` none); anything else, 256.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Depth {
        if get("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return Depth::None;
        }
        let colorterm = get("COLORTERM").unwrap_or_default().to_ascii_lowercase();
        if colorterm == "truecolor" || colorterm == "24bit" || get("WT_SESSION").is_some() {
            return Depth::TrueColor;
        }
        match get("TERM") {
            Some(term) if term == "dumb" => Depth::None,
            Some(term) if !term.is_empty() && !term.contains("256") => Depth::Ansi16,
            _ => Depth::Ansi256,
        }
    }
}

static DEPTH: OnceLock<Depth> = OnceLock::new();

/// The depth of this process's terminal, read once (tests always draw in truecolor and test
/// the other depths through the `_at` functions).
pub fn depth() -> Depth {
    *DEPTH.get_or_init(|| {
        if cfg!(test) {
            Depth::TrueColor
        } else {
            Depth::from_env(|k| std::env::var(k).ok())
        }
    })
}

/// The six levels of the xterm 6x6x6 cube.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn distance(a: (u8, u8, u8), b: (u8, u8, u8)) -> u32 {
    let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).pow(2) as u32;
    d(a.0, b.0) + d(a.1, b.1) + d(a.2, b.2)
}

/// The RGB value of an xterm-256 index from 16 to 255.
fn xterm(i: u8) -> (u8, u8, u8) {
    if i >= 232 {
        let g = 8 + (i - 232) * 10;
        (g, g, g)
    } else {
        let n = i - 16;
        (
            CUBE[usize::from(n / 36)],
            CUBE[usize::from(n / 6 % 6)],
            CUBE[usize::from(n % 6)],
        )
    }
}

/// The nearest xterm-256 index (16 to 255) to `rgb`.
pub fn nearest_256(rgb: (u8, u8, u8)) -> u8 {
    (16..=255u8)
        .min_by_key(|&i| distance(xterm(i), rgb))
        .unwrap_or(16)
}

/// The 16 ANSI colours with xterm's default values.
const ANSI: [(Color, (u8, u8, u8)); 16] = [
    (Color::Black, (0, 0, 0)),
    (Color::Red, (205, 0, 0)),
    (Color::Green, (0, 205, 0)),
    (Color::Yellow, (205, 205, 0)),
    (Color::Blue, (0, 0, 238)),
    (Color::Magenta, (205, 0, 205)),
    (Color::Cyan, (0, 205, 205)),
    (Color::Gray, (229, 229, 229)),
    (Color::DarkGray, (127, 127, 127)),
    (Color::LightRed, (255, 0, 0)),
    (Color::LightGreen, (0, 255, 0)),
    (Color::LightYellow, (255, 255, 0)),
    (Color::LightBlue, (92, 92, 255)),
    (Color::LightMagenta, (255, 0, 255)),
    (Color::LightCyan, (0, 255, 255)),
    (Color::White, (255, 255, 255)),
];

/// The nearest of the 16 ANSI colours by hue, then brightness: terminals tune these 16 freely,
/// so a plain RGB distance to xterm's defaults misnames vibrant tokens (`ok` would become
/// cyan). Low-saturation colours are greys by lightness. A foreground never picks black, the
/// background.
pub fn nearest_16(rgb: (u8, u8, u8), foreground: bool) -> Color {
    let (r, g, b) = (f32::from(rgb.0), f32::from(rgb.1), f32::from(rgb.2));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let value = max / 255.0;
    let saturation = if max == 0.0 { 0.0 } else { (max - min) / max };
    if saturation < 0.25 {
        return match value {
            v if v < 0.2 && !foreground => Color::Black,
            v if v < 0.6 => Color::DarkGray,
            v if v < 0.85 => Color::Gray,
            _ => Color::White,
        };
    }
    let delta = max - min;
    let hue = if max == r {
        60.0 * ((g - b) / delta)
    } else if max == g {
        60.0 * ((b - r) / delta) + 120.0
    } else {
        60.0 * ((r - g) / delta) + 240.0
    }
    .rem_euclid(360.0);
    // red, yellow, green, cyan, blue, magenta: (dark, bright)
    const HUES: [(Color, Color); 6] = [
        (Color::Red, Color::LightRed),
        (Color::Yellow, Color::LightYellow),
        (Color::Green, Color::LightGreen),
        (Color::Cyan, Color::LightCyan),
        (Color::Blue, Color::LightBlue),
        (Color::Magenta, Color::LightMagenta),
    ];
    let sector = ((hue + 30.0) / 60.0).floor() as usize % 6;
    let (dark, bright) = HUES[sector];
    if value >= 0.9 { bright } else { dark }
}

/// True for the syntax tokens a 16-colour terminal still shows.
fn kept_at_16(token: Token) -> bool {
    !matches!(
        token,
        Token::SynFunction
            | Token::SynType
            | Token::SynNumber
            | Token::SynAttribute
            | Token::SynProperty
    )
}

/// The ground of a terminal with sixteen colours.
pub const BLACK: Color = Color::Black;

/// True for a cell colour that nothing has set.
pub fn is_unset(color: Color) -> bool {
    color == Color::Reset
}

/// A token as a foreground (`foreground`) or background colour at `depth`; `None` when the
/// depth shows no colour for it.
pub fn color_at(token: Token, depth: Depth, foreground: bool) -> Option<Color> {
    if token == Token::Text {
        return None;
    }
    let (r, g, b) = rgb(token);
    match depth {
        Depth::TrueColor => Some(Color::Rgb(r, g, b)),
        Depth::Ansi256 => Some(Color::Indexed(nearest_256((r, g, b)))),
        // black ink on a coloured background is the one black foreground
        Depth::Ansi16 if kept_at_16(token) => Some(nearest_16(
            (r, g, b),
            foreground && token != Token::OnColour,
        )),
        Depth::Ansi16 | Depth::None => None,
    }
}

/// `color` with every channel times `factor`, each rounded; a colour that is not RGB stays as it is.
pub fn scaled(color: Color, factor: f32) -> Color {
    match color {
        Color::Rgb(r, g, b) => {
            let at = |c: u8| (f32::from(c) * factor).round().clamp(0.0, 255.0) as u8;
            Color::Rgb(at(r), at(g), at(b))
        }
        other => other,
    }
}

/// The colour of the text token at truecolor: the ink of a cell that sets none.
pub fn text_color() -> Color {
    let (r, g, b) = rgb(Token::Text);
    Color::Rgb(r, g, b)
}

/// The SGR parameters of a colour (`38`/`48` prefixed for foreground/background).
pub fn sgr_color(color: Color, foreground: bool) -> String {
    let (base, ext) = if foreground { (30, "38") } else { (40, "48") };
    match color {
        Color::Rgb(r, g, b) => format!("{ext};2;{r};{g};{b}"),
        Color::Indexed(i) => format!("{ext};5;{i}"),
        named => {
            let at = ANSI.iter().position(|(c, _)| *c == named).unwrap_or(0) as u16;
            let code = if at < 8 {
                base + at
            } else {
                base + 60 + at - 8
            };
            code.to_string()
        }
    }
}
