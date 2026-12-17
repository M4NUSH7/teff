//! The welcome box printed into the scrollback at session start (ADR 0006 A.9, ADR 0007): a
//! `primary` frame; the wordmark logo (3 rows of half blocks, 19 columns) whose rows are the
//! same terminal lines as the first three of the four text lines beside it: bold Teff and
//! the version, the model, the working directory with the git state, and a hint (the fourth
//! text line has blank space under the logo). Narrow terminals stack the text under the logo.
//! Pure: no terminal or git I/O.

use std::path::Path;

use unicode_width::UnicodeWidthStr;

use super::git::GitState;
use crate::transcript::{Line, LineKind, Span, Style};

/// The logo: the wordmark in three rows of half blocks.
pub const LOGO: [&str; 3] = [
    "\u{2584}\u{2588}\u{2584}\u{2584} \u{2584}\u{2584}\u{2584}\u{2584}  \u{2588}\u{2580}\u{2580}  \u{2588}\u{2580}\u{2580}",
    " \u{2588}   \u{2588}\u{2584}\u{2584}\u{2588} \u{2580}\u{2588}\u{2580}\u{2580} \u{2580}\u{2588}\u{2580}\u{2580}",
    " \u{2588}\u{2584}\u{2584} \u{2588}\u{2584}\u{2584}\u{2584}  \u{2588}    \u{2588}  ",
];
const LOGO_WIDTH: usize = 19;
/// Columns between the logo and the text.
const GAP: usize = 3;
/// Columns between the frame and its content, each side.
const PAD: usize = 2;
/// The narrowest text column a frame is drawn for.
const MIN_TEXT: usize = 9;
const HINT: &str = "/help for commands \u{b7} shift+tab to change mode";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Welcome {
    pub version: String,
    /// `provider/model[:variant]` of the orchestrator role, `None` when no model is set.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The working directory as shown (home already shortened to `~`).
    pub cwd: String,
    pub git: Option<GitState>,
}

/// `path` with the home folder shortened to `~`.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    if let Some(rest) = home
        .filter(|h| !h.as_os_str().is_empty())
        .and_then(|h| path.strip_prefix(h).ok())
    {
        let sep = std::path::MAIN_SEPARATOR;
        return if rest.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            format!("~{sep}{}", rest.display())
        };
    }
    path.display().to_string()
}

fn width_of(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.text.width()).sum()
}

/// The longest prefix of `text` at most `max` columns wide.
fn take_cols(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        let w = c.to_string().width();
        if used + w > max {
            return &text[..i];
        }
        used += w;
    }
    text
}

/// The longest suffix of `text` at most `max` columns wide.
fn take_last_cols(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices().rev() {
        let w = c.to_string().width();
        if used + w > max {
            return &text[i + c.len_utf8()..];
        }
        used += w;
    }
    text
}

/// Cuts `spans` to `max` columns, ending in `…` when anything was cut.
fn truncate(spans: &[Span], max: usize) -> Vec<Span> {
    if width_of(spans) <= max {
        return spans.to_vec();
    }
    let mut out = Vec::new();
    let mut left = max.saturating_sub(1);
    for span in spans {
        let piece = take_cols(&span.text, left);
        if !piece.is_empty() {
            out.push(Span::new(piece, span.style));
        }
        left -= piece.width();
        if piece.len() < span.text.len() {
            break;
        }
    }
    if max > 0 {
        out.push(Span::new("\u{2026}", Style::Dim));
    }
    out
}

fn dot() -> Span {
    Span::new(" \u{b7} ", Style::Dim)
}

fn title(info: &Welcome) -> Vec<Span> {
    vec![
        Span::new("Teff", Style::Bold),
        Span::new(format!(" v{}", info.version), Style::Dim),
    ]
}

/// The model's name (after its provider), variant and effort.
fn model(info: &Welcome) -> Vec<Span> {
    let Some(id) = info.model.as_deref().filter(|m| !m.is_empty()) else {
        return vec![Span::new("no model - /model", Style::Dim)];
    };
    let tail = id.rsplit('/').next().unwrap_or(id);
    let (name, variant) = match tail.rsplit_once(':') {
        Some((n, v)) if !v.is_empty() => (n, Some(v)),
        _ => (tail, None),
    };
    let mut spans = vec![Span::plain(name)];
    if let Some(v) = variant {
        spans.push(dot());
        spans.push(Span::plain(v));
    }
    if let Some(e) = info.effort.as_deref().filter(|e| !e.is_empty()) {
        spans.push(dot());
        spans.push(Span::plain(format!("effort {e}")));
    }
    spans
}

/// ` on {branch} ↑a ↓b · n changed`.
fn git_spans(git: &GitState) -> Vec<Span> {
    let mut spans = vec![
        Span::new(" on ", Style::Dim),
        Span::new(git.branch.clone(), Style::Agent),
    ];
    let mut tail = Vec::new();
    if let Some((ahead, behind)) = git.ahead_behind {
        tail.push(format!("\u{2191}{ahead} \u{2193}{behind}"));
    }
    if git.changed > 0 {
        tail.push(format!("{} changed", git.changed));
    }
    if !tail.is_empty() {
        spans.push(Span::new(format!(" {}", tail.join(" \u{b7} ")), Style::Dim));
    }
    spans
}

/// The working directory and the git state; a long directory is cut from the left first.
fn place(info: &Welcome, max: usize) -> Vec<Span> {
    let git = info.git.as_ref().map(git_spans).unwrap_or_default();
    let full = info.cwd.width() + width_of(&git);
    let mut spans = if full <= max {
        vec![Span::new(info.cwd.clone(), Style::Path)]
    } else {
        let budget = max.saturating_sub(width_of(&git));
        if budget < MIN_TEXT {
            let mut all = vec![Span::new(info.cwd.clone(), Style::Path)];
            all.extend(git);
            return truncate(&all, max);
        }
        vec![
            Span::new("\u{2026}", Style::Dim),
            Span::new(take_last_cols(&info.cwd, budget - 1), Style::Path),
        ]
    };
    spans.extend(git);
    spans
}

fn hint() -> Vec<Span> {
    vec![Span::new(HINT, Style::Dim)]
}

fn line(spans: Vec<Span>) -> Line {
    Line::new(LineKind::Status, spans)
}

/// The four text rows cut to `max` columns.
fn texts(info: &Welcome, max: usize) -> [Vec<Span>; 4] {
    [
        truncate(&title(info), max),
        truncate(&model(info), max),
        place(info, max),
        truncate(&hint(), max),
    ]
}

/// One framed row: `│`, padding, the content padded to `inner`, padding, `│`.
fn framed(content: Vec<Span>, inner: usize) -> Line {
    let fill = inner.saturating_sub(width_of(&content));
    let mut spans = vec![
        Span::new("\u{2502}", Style::Primary),
        Span::plain(" ".repeat(PAD)),
    ];
    spans.extend(content);
    spans.push(Span::plain(" ".repeat(fill + PAD)));
    spans.push(Span::new("\u{2502}", Style::Primary));
    line(spans)
}

fn rule(left: &str, right: &str, inner: usize) -> Line {
    line(vec![Span::new(
        format!("{left}{}{right}", "\u{2500}".repeat(inner + 2 * PAD)),
        Style::Primary,
    )])
}

/// The box across the whole of `width` columns (inner width `width - 2 - 2*PAD`), then one blank line.
pub fn lines(info: &Welcome, width: u16) -> Vec<Line> {
    let width = usize::from(width);
    let natural = texts(info, usize::MAX)
        .iter()
        .map(|r| width_of(r))
        .max()
        .unwrap_or(0);
    let frame = 2 + 2 * PAD;
    // the frame spans the terminal, with no upper bound
    let span = width;
    let styles = [Style::LogoA, Style::LogoB, Style::LogoC];
    let logo = |i: usize| Span::new(LOGO[i], styles[i]);
    let mut out = Vec::new();
    if frame + LOGO_WIDTH + GAP + natural <= width {
        // the logo rows and the text rows are the same lines; the frame spans the terminal
        let inner = (LOGO_WIDTH + GAP + natural).max(span - frame);
        out.push(rule("\u{256d}", "\u{256e}", inner));
        out.push(framed(Vec::new(), inner));
        for (i, text) in texts(info, natural).into_iter().enumerate() {
            let mark = match LOGO.get(i) {
                Some(row) => Span::new(*row, styles[i]),
                None => Span::plain(" ".repeat(LOGO_WIDTH)),
            };
            let mut spans = vec![mark, Span::plain(" ".repeat(GAP))];
            spans.extend(text);
            out.push(framed(spans, inner));
        }
        out.push(framed(Vec::new(), inner));
        out.push(rule("\u{2570}", "\u{256f}", inner));
    } else if width >= frame + MIN_TEXT {
        // stacked: the logo, then the text under it
        let inner = span - frame;
        out.push(rule("\u{256d}", "\u{256e}", inner));
        out.push(framed(Vec::new(), inner));
        for i in 0..LOGO.len() {
            out.push(framed(vec![logo(i)], inner));
        }
        out.push(framed(Vec::new(), inner));
        for text in texts(info, inner) {
            out.push(framed(text, inner));
        }
        out.push(framed(Vec::new(), inner));
        out.push(rule("\u{2570}", "\u{256f}", inner));
    } else {
        out.extend(texts(info, width).into_iter().map(line));
    }
    out.push(line(Vec::new()));
    out
}
