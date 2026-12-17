//! The prompt of the full screen: a raised panel whose bar shows the mode, and the rows under it.

#![allow(dead_code, reason = "the full screen draws the prompt box")]

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::Paragraph;
use teff_core::protocol::PermissionMode;
use teff_core::user_shell::HIDDEN;
use unicode_width::UnicodeWidthChar;

use super::activity;
use super::app::App;
use super::theme::{self, Depth, Token};
use super::view::{MAX_INPUT, width_of};
use super::{palette, prompt, shell_mode};

/// The bar down the left of the box, and its last row.
const BAR: &str = "\u{2503}";
const BAR_END: &str = "\u{2579}";
/// Between the parts of the metadata row.
const SEP: &str = " \u{b7} ";
/// The examples of an empty prompt, one per turn count.
const EXAMPLES: [&str; 3] = ["Fix a TODO in the codebase", "What is the tech stack of this project?", "Fix the failing tests"];
/// The answers of a permission question, as drawn.
const CHOICES: [&str; 3] = ["Allow once", "Always allow", "Deny"];
/// The keys of the answers.
const CHOICE_KEYS: &str = "y  a  n";
/// Terminal rows below which the box drops its two blank rows.
const SHORT_ROWS: u16 = 20;
/// Columns of the foot row between its left and right parts at least.
const GAP: usize = 2;

// [SOT:tui:question] a question with buttons in place of the prompt
/// A question that stands where the prompt is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    /// What is asked about: a command, a folder.
    pub subject: String,
    /// Why, in plain words; one row for each line.
    pub reason: String,
    /// The key and the word of each answer.
    pub buttons: Vec<(char, String)>,
    /// Until when an answer counts.
    pub due: Option<Instant>,
    pub accent: Token,
}

/// What a key does to a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionKey {
    /// The button with this key is pressed.
    Press(char),
    /// The choice moved to this button.
    Move(usize),
    /// The key means nothing to the question.
    Ignored,
}

/// What `key` does to `question`; `choice` is the chosen button, `since` is when the question came up (`None`: long ago).
pub fn question_key(question: &Question, choice: Option<usize>, _since: Option<Instant>, key: KeyEvent, _now: Instant) -> QuestionKey {
    if question.buttons.is_empty() || key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return QuestionKey::Ignored;
    }
    let last = question.buttons.len() - 1;
    match key.code {
        KeyCode::Char(c) => {
            let c = c.to_ascii_lowercase();
            if question.buttons.iter().any(|(k, _)| *k == c) { QuestionKey::Press(c) } else { QuestionKey::Ignored }
        }
        KeyCode::Left => QuestionKey::Move(choice.map_or(last, |i| if i == 0 { last } else { i - 1 })),
        KeyCode::Right => QuestionKey::Move(choice.map_or(0, |i| if i >= last { 0 } else { i + 1 })),
        KeyCode::Enter => choice.and_then(|i| question.buttons.get(i)).map_or(QuestionKey::Ignored, |(k, _)| QuestionKey::Press(*k)),
        _ => QuestionKey::Ignored,
    }
}

/// The padding at each side of the text.
fn pad(width: u16) -> u16 {
    if width < 60 { 1 } else { 2 }
}

/// Columns the text has in a box of `width` columns.
fn inner_width(width: u16) -> u16 {
    width.saturating_sub(1 + 2 * pad(width))
}

/// Rows the question or the text may take on a terminal of `rows` rows.
fn text_cap(rows: u16) -> u16 {
    (rows / 3).max(6)
}

/// The lines of the attachments, at most `MAX_INPUT`.
fn attachments(app: &App) -> Vec<String> {
    app.input.attachments().iter().take(usize::from(MAX_INPUT)).map(|a| a.line()).collect()
}

/// The style of a token as a foreground: its colour, dim without one, nothing for plain text.
fn ink(token: Token, depth: Depth) -> RStyle {
    match theme::color_at(token, depth, true) {
        Some(color) => RStyle::default().fg(color),
        None if matches!(token, Token::Dim | Token::Faint) => RStyle::default().add_modifier(Modifier::DIM),
        None => RStyle::default(),
    }
}

/// Rows the box takes at `width` columns on a terminal of `rows` rows.
pub fn height(app: &App, width: u16, rows: u16) -> u16 {
    let inner = inner_width(width);
    let blanks = if rows < SHORT_ROWS { 0 } else { 2 };
    if !app.approvals.is_empty() {
        let body = u16::try_from(question_rows(app, inner, rows).len()).unwrap_or(u16::MAX);
        return body.saturating_add(2 + blanks);
    }
    let cap = if rows < SHORT_ROWS { 2 } else { text_cap(rows) };
    let text = app.input.rows(inner).clamp(1, cap);
    let attached = u16::try_from(attachments(app).len()).unwrap_or(u16::MAX);
    text + attached + if rows < SHORT_ROWS { 1 } else { 3 }
}

// [SOT:tui:prompt-box] the raised panel: bar, text and metadata, or the permission question in its place
/// Draws the box, or the permission question that takes its place, in `area`.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    draw_at(frame, area, app, now, theme::depth());
}

/// [`draw`] for a colour depth.
pub fn draw_at(frame: &mut Frame, area: Rect, app: &App, _now: Instant, depth: Depth) {
    let area = area.intersection(frame.area());
    if area.width < 2 || area.height == 0 {
        return;
    }
    let rows = frame.area().height;
    let asking = !app.approvals.is_empty();
    let bar = if asking { Token::Warn } else { accent(app) };
    let raised = palette::surface_at(Token::Raised, depth);
    {
        let buf = frame.buffer_mut();
        if let Some(bg) = raised {
            buf.set_style(area, RStyle::default().bg(bg));
        }
        for y in area.top()..area.bottom() {
            let symbol = if y + 1 == area.bottom() { BAR_END } else { BAR };
            buf.set_string(area.x, y, symbol, ink(bar, depth));
        }
    }
    let x = area.x + 1 + pad(area.width).min(area.width - 1);
    let inner = inner_width(area.width).min(area.right().saturating_sub(x));
    if inner > 0 {
        let body = Rect::new(x, area.y, inner, area.height);
        if asking {
            draw_question(frame, body, app, depth, rows);
        } else {
            draw_input(frame, body, app, depth);
        }
    }
    if let Some(bg) = raised {
        // a widget that sets its own style may have cleared the ground: put it back
        let buf = frame.buffer_mut();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if theme::is_unset(buf[(x, y)].bg) {
                    buf[(x, y)].set_bg(bg);
                }
            }
        }
    }
}

/// One row of spans at `y` inside `body`.
fn put(frame: &mut Frame, body: Rect, y: u16, line: RLine<'static>) {
    if y < body.bottom() {
        frame.render_widget(Paragraph::new(line), Rect::new(body.x, y, body.width, 1));
    }
}

/// The blank row, the attachments, the text, the metadata row and the blank row.
fn draw_input(frame: &mut Frame, body: Rect, app: &App, depth: Depth) {
    let attached = attachments(app);
    let want = u16::try_from(attached.len()).unwrap_or(u16::MAX);
    let blank = u16::from(body.height >= want.saturating_add(4));
    let meta = u16::from(body.height >= 2);
    let top = body.y + blank;
    let end = body.bottom() - blank - meta;
    let shown = want.min(end.saturating_sub(top).saturating_sub(1));
    for (i, text) in attached.into_iter().take(usize::from(shown)).enumerate() {
        put(frame, body, top + i as u16, RLine::from(RSpan::styled(text, ink(Token::Dim, depth))));
    }
    let text_y = top + shown;
    if end > text_y {
        let text = Rect::new(body.x, text_y, body.width, end - text_y);
        frame.render_widget(app.input.widget(), text);
        if let Some((offset, words)) = placeholder(app) {
            let at = body.x + offset.min(body.width.saturating_sub(1));
            let room = usize::from(body.right() - at);
            frame.buffer_mut().set_stringn(at, text_y, words, room, ink(Token::Dim, depth));
        }
    }
    if meta == 1 {
        put(frame, body, end, meta_row_at(app, body.width, depth));
    }
}

/// The example an empty input shows and the column it starts at.
fn placeholder(app: &App) -> Option<(u16, String)> {
    let text = app.input.text();
    if text == "!" {
        return Some((2, "Run a command\u{2026} \"git status\"".to_owned()));
    }
    if !text.is_empty() {
        return None;
    }
    Some(match &app.focus {
        Some(focus) => (0, format!("Message {}\u{2026}", focus.agent.0)),
        None => (0, format!("Ask anything\u{2026} \"{}\"", EXAMPLES[app.turns as usize % EXAMPLES.len()])),
    })
}

/// The question text, wrapped to `width` and cut to the rows a terminal of `rows` rows allows.
fn question_rows(app: &App, width: u16, rows: u16) -> Vec<String> {
    let Some(first) = app.approvals.front() else {
        return Vec::new();
    };
    let ask = prompt::ask_text(&first.action, &first.reason);
    let mut wrapped = wrap(ask.strip_prefix("ask  ").unwrap_or(&ask), usize::from(width));
    let cap = usize::from(text_cap(rows));
    if wrapped.len() > cap {
        let cut = wrapped.len() - (cap - 1);
        wrapped.truncate(cap - 1);
        wrapped.push(format!("\u{2026} +{cut} rows"));
    }
    wrapped
}

/// The title, the question and the choices.
fn draw_question(frame: &mut Frame, body: Rect, app: &App, depth: Depth, rows: u16) {
    let text = question_rows(app, body.width, rows);
    let need = u16::try_from(text.len()).unwrap_or(u16::MAX).saturating_add(2);
    let mut y = body.y + u16::from(body.height >= need.saturating_add(2));
    let mut title = vec![
        RSpan::styled("\u{25b3}", ink(Token::Warn, depth)),
        RSpan::raw(" Permission required"),
    ];
    let waiting = app.approvals.len() - 1;
    if waiting > 0 {
        title.push(RSpan::styled(format!(" (+{waiting} waiting)"), ink(Token::Dim, depth)));
    }
    put(frame, body, y, RLine::from(title));
    y += 1;
    for row in text {
        put(frame, body, y, RLine::from(RSpan::raw(row)));
        y += 1;
    }
    let mut spans = Vec::new();
    for (i, name) in CHOICES.iter().enumerate() {
        let style = if app.ask_choice == Some(i) { palette::selected_at(depth) } else { RStyle::default() };
        if i > 0 {
            spans.push(RSpan::raw(" "));
        }
        spans.push(RSpan::styled(format!(" {name} "), style));
    }
    let used: usize = spans.iter().map(RSpan::width).sum();
    let keys = width_of(CHOICE_KEYS);
    if used + 2 + keys <= usize::from(body.width) {
        spans.push(RSpan::raw(" ".repeat(usize::from(body.width) - used - keys)));
        spans.push(RSpan::styled(CHOICE_KEYS, ink(Token::Dim, depth)));
    }
    put(frame, body, y, RLine::from(spans));
}

/// `text` broken into rows of at most `width` columns, at spaces where it can, and after every newline.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for word in line.split(' ') {
            let w = width_of(word);
            if used > 0 && used + 1 + w > width {
                out.push(std::mem::take(&mut row));
                used = 0;
            }
            if used > 0 {
                row.push(' ');
                used += 1;
            }
            if w <= width {
                row.push_str(word);
                used += w;
                continue;
            }
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if used + cw > width {
                    out.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push(c);
                used += cw;
            }
        }
        out.push(row);
    }
    out
}

/// `text` cut to `max` columns, ending in an ellipsis when anything was cut.
fn cut_end(text: &str, max: usize) -> String {
    if width_of(text) <= max {
        return text.to_owned();
    }
    let mut left = max.saturating_sub(1);
    let mut out = String::new();
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if w > left {
            break;
        }
        left -= w;
        out.push(c);
    }
    if max > 0 {
        out.push('\u{2026}');
    }
    out
}

/// `text` cut to `max` columns from its start, beginning with an ellipsis when anything was cut.
fn cut_start(text: &str, max: usize) -> String {
    if width_of(text) <= max {
        return text.to_owned();
    }
    let mut left = max.saturating_sub(1);
    let mut kept: Vec<char> = Vec::new();
    for c in text.chars().rev() {
        let w = c.width().unwrap_or(0);
        if w > left {
            break;
        }
        left -= w;
        kept.push(c);
    }
    let mut out = String::new();
    if max > 0 {
        out.push('\u{2026}');
    }
    out.extend(kept.into_iter().rev());
    out
}

/// The width of a row of spans.
fn spans_width(spans: &[RSpan<'static>]) -> usize {
    spans.iter().map(RSpan::width).sum()
}

/// The colour of the bar: shell input, a focused agent, or the permission mode.
pub fn accent(app: &App) -> Token {
    if shell_mode::look(app).label.is_some() {
        Token::Shell
    } else if app.focus.is_some() {
        Token::Agent
    } else {
        match app.mode {
            PermissionMode::Manual => Token::Ok,
            PermissionMode::Auto => Token::Warn,
            PermissionMode::Yolo => Token::Err,
        }
    }
}

/// The row under the text: mode, model and effort at the left, context and cost at the right.
pub fn meta_row(app: &App, width: u16) -> RLine<'static> {
    meta_row_at(app, width, theme::depth())
}

/// [`meta_row`] for a colour depth.
fn meta_row_at(app: &App, width: u16, depth: Depth) -> RLine<'static> {
    let width = usize::from(width);
    let accent = ink(accent(app), depth);
    let dim = ink(Token::Dim, depth);
    let look = shell_mode::look(app);
    let shell = look.label.is_some();
    let word = if shell {
        if look.label.is_some_and(|label| label.contains(HIDDEN)) { format!("Shell{SEP}hidden") } else { "Shell".to_owned() }
    } else if let Some(focus) = &app.focus {
        focus.agent.0.clone()
    } else {
        let mode = app.mode.as_str();
        let mut chars = mode.chars();
        chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
    };
    let model = (!shell).then(|| app.model_name());
    let effort = app.welcome_info.as_ref().and_then(|w| w.effort.clone()).filter(|_| !shell);
    let totals = app.totals();
    let percent = totals.context_percent();
    let cost = format!("${:.2}", totals.cost_usd);
    let ran = app.turns > 0;

    let left = |model: Option<&str>, effort: Option<&str>| {
        let mut spans = vec![RSpan::styled(word.clone(), accent)];
        if let Some(model) = model {
            spans.push(RSpan::styled(SEP, dim));
            spans.push(RSpan::raw(model.to_owned()));
        }
        if let Some(effort) = effort {
            spans.push(RSpan::styled(SEP, dim));
            spans.push(RSpan::styled(effort.to_owned(), ink(Token::Warn, depth)));
        }
        spans
    };
    let right = |with_cost: bool| {
        let token = if percent >= 90 {
            Token::Err
        } else if percent >= 70 {
            Token::Warn
        } else {
            Token::Dim
        };
        let mut spans = vec![RSpan::styled(format!("{percent}% context"), ink(token, depth))];
        if with_cost {
            spans.push(RSpan::styled(SEP, dim));
            spans.push(RSpan::styled(cost.clone(), dim));
        }
        spans
    };
    let join = |mut left: Vec<RSpan<'static>>, right: Vec<RSpan<'static>>| {
        if !right.is_empty() {
            let gap = width.saturating_sub(spans_width(&left) + spans_width(&right));
            left.push(RSpan::raw(" ".repeat(gap)));
            left.extend(right);
        }
        RLine::from(left)
    };

    // the cost goes first, then the effort, then the share
    for (with_effort, with_cost, with_share) in [(true, true, true), (true, false, true), (false, false, true), (false, false, false)] {
        let left = left(model.as_deref(), effort.as_deref().filter(|_| with_effort));
        let right = if ran && with_share { right(with_cost) } else { Vec::new() };
        let right_width = if right.is_empty() { 0 } else { spans_width(&right) + GAP };
        if spans_width(&left) + right_width <= width {
            return join(left, right);
        }
    }
    // last, the model is cut
    let head = width_of(&word) + width_of(SEP);
    match model {
        Some(model) if width > head => RLine::from(left(Some(&cut_end(&model, width - head)), None)),
        _ => RLine::from(RSpan::styled(cut_end(&word, width), accent)),
    }
}

/// The row under the box: the folder and branch at the left, the running work and the keys at the right.
pub fn foot_row(app: &App, width: u16) -> RLine<'static> {
    foot_row_at(app, width, theme::depth())
}

/// [`foot_row`] for a colour depth.
fn foot_row_at(app: &App, width: u16, depth: Depth) -> RLine<'static> {
    let width = usize::from(width);
    let dim = ink(Token::Dim, depth);
    let cwd = app
        .welcome_info
        .as_ref()
        .map(|w| w.cwd.clone())
        .filter(|cwd| !cwd.is_empty())
        .unwrap_or_else(|| app.project.clone());
    let left = match app.branch.as_deref().filter(|b| !b.is_empty()) {
        Some(branch) => format!("{cwd}:{branch}"),
        None => cwd,
    };
    let counts = activity::counts(app);
    let mut running: Vec<RSpan<'static>> = Vec::new();
    if !counts.is_empty() {
        running.push(RSpan::styled(counts, dim));
        running.push(RSpan::raw("  ctrl+t"));
    }
    let mut full = running.clone();
    if !full.is_empty() {
        full.push(RSpan::raw("  "));
    }
    full.push(RSpan::raw("/"));
    full.push(RSpan::styled(" commands", dim));
    let left_width = width_of(&left);
    let (right, left) = if left_width + GAP + spans_width(&full) <= width {
        (full, left)
    } else {
        let reserved = if running.is_empty() { 0 } else { spans_width(&running) + GAP };
        (running, cut_start(&left, width.saturating_sub(reserved)))
    };
    let mut spans = vec![RSpan::styled(left, dim)];
    if !right.is_empty() {
        let gap = width.saturating_sub(spans_width(&spans) + spans_width(&right));
        spans.push(RSpan::raw(" ".repeat(gap)));
        spans.extend(right);
    }
    RLine::from(spans)
}
