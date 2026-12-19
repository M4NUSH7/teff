//! The prompt of the full screen: a raised panel whose bar shows the mode, and the rows under it.

#![allow(dead_code, reason = "the full screen draws the prompt box")]

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan, Text};
use ratatui::widgets::Paragraph;
use teff_core::protocol::PermissionMode;
use teff_core::user_shell::HIDDEN;

use super::app::App;
use super::parts::{self, Ctx};
use super::space::{self, Size};
use super::theme::{self, Depth, Token};
use super::view::{self, MAX_INPUT, width_of};
use super::{activity, marks, palette, prompt, shell_mode};

/// One row of a box as spans, without its bar.
type Row = Vec<RSpan<'static>>;

/// Between the parts of the model line.
const SEP: &str = " \u{b7} ";
/// The examples of an empty prompt, one per turn count.
const EXAMPLES: [&str; 3] = ["Fix a TODO in the codebase", "What is the tech stack of this project?", "Fix the failing tests"];
/// The key that opens the whole text of a question.
const READ_ALL: &str = "ctrl+o read all";
/// A question takes no key for this long after it came up.
const ASK_DELAY: Duration = Duration::from_millis(300);
/// Rows of text a question shows at most, command and reason together.
const QUESTION_ROWS: usize = 6;
/// The seconds left from which the time of a helper's question is yellow.
const DEADLINE_WARN: u64 = 10;
/// The narrowest a shortened branch is shown.
const BRANCH_MIN: usize = 8;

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

/// What `key` does to `question`: no key counts in the first 300 ms, and the first button is chosen while `choice` is `None`.
pub fn question_key(question: &Question, choice: Option<usize>, since: Option<Instant>, key: KeyEvent, now: Instant) -> QuestionKey {
    if question.buttons.is_empty() || key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return QuestionKey::Ignored;
    }
    if since.is_some_and(|s| now.saturating_duration_since(s) < ASK_DELAY) {
        return QuestionKey::Ignored;
    }
    let last = question.buttons.len() - 1;
    let at = choice.unwrap_or(0).min(last);
    match key.code {
        KeyCode::Char(c) => {
            let c = c.to_ascii_lowercase();
            if question.buttons.iter().any(|(k, _)| *k == c) { QuestionKey::Press(c) } else { QuestionKey::Ignored }
        }
        KeyCode::Left => QuestionKey::Move(if at == 0 { last } else { at - 1 }),
        KeyCode::Right => QuestionKey::Move(if at >= last { 0 } else { at + 1 }),
        KeyCode::Enter => question.buttons.get(at).map_or(QuestionKey::Ignored, |(k, _)| QuestionKey::Press(*k)),
        _ => QuestionKey::Ignored,
    }
}

/// The columns of the text of a box `width` columns wide.
fn text_cols(width: u16) -> u16 {
    u16::try_from(parts::text_width(usize::from(width))).unwrap_or(u16::MAX)
}

/// The whole text of the pasted chip whose reader is open.
fn reading(app: &App) -> Option<String> {
    app.asking.as_ref().filter(|q| q.title == prompt::READER_TITLE).map(|q| q.subject.clone())
}

/// The rows of a chip reader: the whole text wrapped inside the panel's insets.
fn reader_rows(text: &str, width: usize) -> Vec<Row> {
    parts::reader(text, width).into_iter().map(|line| line.spans).collect()
}

/// The lines of the attachments, at most `MAX_INPUT`.
fn attachments(app: &App) -> Vec<String> {
    app.input.attachments().iter().take(usize::from(MAX_INPUT)).map(|a| a.line()).collect()
}

/// Rows the box takes at `width` columns on a terminal of `rows` rows.
pub fn height(app: &App, width: u16, rows: u16) -> u16 {
    let size = Size::of(width, rows);
    let tw = text_cols(width);
    let text = if let Some(text) = reading(app) {
        let lines = parts::reader(&text, usize::from(width)).len();
        u16::try_from(lines).unwrap_or(u16::MAX).clamp(1, size.prompt_max()).saturating_add(1)
    } else {
        match app.question() {
            Some(question) => u16::try_from(question_flow(&question, usize::from(tw)).len()).unwrap_or(u16::MAX).saturating_add(2),
            None => {
                let text = app.input.rows(tw).clamp(1, size.prompt_max());
                let attached = u16::try_from(attachments(app).len()).unwrap_or(u16::MAX);
                text.saturating_add(attached).saturating_add(1)
            }
        }
    };
    text.saturating_add(size.prompt_top()).saturating_add(size.prompt_mid()).saturating_add(size.prompt_bottom())
}

// [SOT:tui:prompt-box] the raised panel: bar, text and model line, or the question in its place
/// Draws the box, or the question that takes its place, in `area`.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    draw_at(frame, area, app, now, theme::depth());
}

/// [`draw`] for a colour depth.
pub fn draw_at(frame: &mut Frame, area: Rect, app: &App, now: Instant, depth: Depth) {
    let area = area.intersection(frame.area());
    if area.width < 2 || area.height == 0 {
        return;
    }
    let ctx = Ctx { depth, plain: marks::plain() };
    let size = Size::of(frame.area().width, frame.area().height);
    let tw = usize::from(text_cols(area.width));
    let h = usize::from(area.height);
    let question = app.question();
    let (bar, rows, typed) = if let Some(text) = reading(app) {
        (accent(app), reader_rows(&text, usize::from(area.width)), None)
    } else {
        match &question {
            Some(q) => (q.accent, question_rows(app, q, tw, size, h, now, ctx), None),
            None => {
                let (rows, at, text_h) = input_rows(app, tw, size, h, depth);
                (accent(app), rows, Some((at, text_h)))
            }
        }
    };
    let lines = parts::bar_rows_at(rows, bar, Token::Raised, usize::from(area.width), ctx);
    frame.render_widget(Paragraph::new(Text::from(lines)), area);
    if let Some((at, text_h)) = typed {
        let top = u16::try_from(at).unwrap_or(u16::MAX);
        let text = Rect::new(area.x + space::TEXT, area.y.saturating_add(top), u16::try_from(tw).unwrap_or(u16::MAX), u16::try_from(text_h).unwrap_or(u16::MAX))
            .intersection(area);
        if text.width > 0 && text.height > 0 {
            frame.render_widget(app.input.widget(), text);
            if let Some((offset, words)) = placeholder(app) {
                let room = usize::from(text.width).saturating_sub(usize::from(offset));
                let words = fit_words(&words, room);
                if !words.is_empty() {
                    frame.buffer_mut().set_stringn(text.x + offset, text.y, words, room, parts::style_at(Token::Dim, depth));
                }
            }
        }
    }
    if let Some(bg) = palette::surface_at(Token::Raised, depth) {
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

/// The blank rows above and below the text and before the model line that `room` rows allow: the bottom goes first, then the top, then the one before the model line.
fn pads(size: Size, room: usize) -> [usize; 3] {
    let mut pad = [usize::from(size.prompt_top()), usize::from(size.prompt_mid()), usize::from(size.prompt_bottom())];
    for i in [2usize, 0, 1] {
        if pad.iter().sum::<usize>() > room {
            pad[i] = 0;
        }
    }
    pad
}

/// The rows of the box in `h` rows, the row of the text and the rows it has.
fn input_rows(app: &App, tw: usize, size: Size, h: usize, depth: Depth) -> (Vec<Row>, usize, usize) {
    let model = usize::from(h >= 2);
    let [top, mid, bottom] = pads(size, h.saturating_sub(model + 1));
    let rest = h.saturating_sub(top + mid + bottom + model).max(1);
    let wanted = attachments(app);
    let shown = wanted.len().min(rest - 1);
    let text_h = rest - shown;
    let dim = parts::style_at(Token::Dim, depth);
    let mut rows: Vec<Row> = Vec::new();
    rows.extend(std::iter::repeat_n(Vec::new(), top));
    for line in wanted.into_iter().take(shown) {
        rows.push(vec![RSpan::styled(parts::cut_end(&line, tw).text, dim)]);
    }
    let at = rows.len();
    rows.extend(std::iter::repeat_n(Vec::new(), text_h));
    rows.extend(std::iter::repeat_n(Vec::new(), mid));
    if model == 1 {
        rows.push(meta_row_at(app, u16::try_from(tw).unwrap_or(u16::MAX), depth).spans);
    }
    rows.extend(std::iter::repeat_n(Vec::new(), bottom));
    rows.truncate(h);
    (rows, at, text_h)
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

/// The words of `text` that fit `room` columns from its start; never a part of a word.
fn fit_words(text: &str, room: usize) -> String {
    let mut out = String::new();
    for word in text.split(' ') {
        let next = if out.is_empty() { word.to_owned() } else { format!("{out} {word}") };
        if width_of(&next) > room {
            break;
        }
        out = next;
    }
    out
}

/// One row of the text of a question.
struct FlowRow {
    text: String,
    /// The reason is dim, the command is not.
    dim: bool,
    /// The row ends in the key that opens the whole text.
    read_all: bool,
}

/// The rows of the command and the reason in `tw` columns: at most six, the sixth ends in the key to read all.
fn question_flow(question: &Question, tw: usize) -> Vec<FlowRow> {
    let mut flow: Vec<FlowRow> = Vec::new();
    if !question.subject.is_empty() {
        flow.extend(parts::wrap_at(&question.subject, tw).into_iter().map(|text| FlowRow { text, dim: false, read_all: false }));
    }
    for line in question.reason.lines() {
        flow.extend(parts::wrap_at(line, tw).into_iter().map(|text| FlowRow { text, dim: true, read_all: false }));
    }
    if flow.len() > QUESTION_ROWS {
        flow.truncate(QUESTION_ROWS);
        if let Some(last) = flow.last_mut() {
            last.text = fit_words(&last.text, tw.saturating_sub(width_of(READ_ALL) + usize::from(space::GAP_CELL)));
            last.read_all = true;
        }
    }
    flow
}

/// The button that counts as chosen: the one picked, else the first once the question has had its 300 ms.
fn chosen(app: &App, question: &Question, now: Instant) -> Option<usize> {
    let settled = app.ask_since.is_none_or(|s| now.saturating_duration_since(s) >= ASK_DELAY);
    app.ask_choice.filter(|i| *i < question.buttons.len()).or_else(|| (settled && !question.buttons.is_empty()).then_some(0))
}

/// The time left until `due` as `1:40 left`, yellow in the last seconds.
fn time_left(due: Instant, now: Instant, depth: Depth) -> Row {
    let secs = due.saturating_duration_since(now).as_secs();
    let token = if secs <= DEADLINE_WARN { Token::Warn } else { Token::Dim };
    vec![RSpan::styled(format!("{}:{:02} left", secs / 60, secs % 60), parts::style_at(token, depth))]
}

/// The title row: the title, the questions that wait, and at the right the time left.
fn title_row(app: &App, question: &Question, tw: usize, now: Instant, depth: Depth) -> Row {
    let mut left = vec![RSpan::styled(question.title.clone(), RStyle::default().add_modifier(Modifier::BOLD))];
    let waiting = if app.asking.is_some() { app.approvals.len() } else { app.approvals.len().saturating_sub(1) };
    if waiting > 0 {
        left.push(RSpan::styled(format!("   +{waiting} waiting"), parts::style_at(Token::Dim, depth)));
    }
    match question.due {
        Some(due) => parts::spread(left, time_left(due, now, depth), tw),
        None => left,
    }
}

/// The rows of a question in `h` rows: padding, the title, the text, a blank row, the buttons, padding.
fn question_rows(app: &App, question: &Question, tw: usize, size: Size, h: usize, now: Instant, ctx: Ctx) -> Vec<Row> {
    let flow = question_flow(question, tw);
    let mut pad = [usize::from(size.prompt_top()), usize::from(size.prompt_mid()), usize::from(size.prompt_bottom())];
    let mut keep = flow.len();
    for i in [2usize, 0, 1] {
        if 2 + keep + pad.iter().sum::<usize>() > h {
            pad[i] = 0;
        }
    }
    if 2 + keep + pad.iter().sum::<usize>() > h {
        keep = h.saturating_sub(2);
    }
    let mut rows: Vec<Row> = Vec::new();
    rows.extend(std::iter::repeat_n(Vec::new(), pad[0]));
    rows.push(title_row(app, question, tw, now, ctx.depth));
    for row in flow.into_iter().take(keep) {
        let style = if row.dim { parts::style_at(Token::Dim, ctx.depth) } else { RStyle::default() };
        let text = vec![RSpan::styled(row.text, style)];
        rows.push(if row.read_all { parts::spread(text, vec![RSpan::styled(READ_ALL, parts::style_at(Token::Dim, ctx.depth))], tw) } else { text });
    }
    rows.extend(std::iter::repeat_n(Vec::new(), pad[1]));
    rows.push(parts::buttons_at(&question.buttons, chosen(app, question, now), ctx));
    rows.extend(std::iter::repeat_n(Vec::new(), pad[2]));
    rows.truncate(h);
    rows.resize(h, Vec::new());
    rows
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
    let accent = parts::style_at(accent(app), depth);
    let dim = parts::style_at(Token::Dim, depth);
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
    let unknown = totals.context_used < 0.0;
    // the share needs a counted token: before the first usage report only the cost is known
    let counted = totals.input + totals.cache_read + totals.cache_write > 0;
    let cost = format!("${:.2}", totals.cost_usd);
    let ran = app.turns > 0;
    let gap = " ".repeat(usize::from(space::GAP_CELL));

    let left = |model: Option<&str>, effort: Option<&str>| {
        let mut spans = vec![RSpan::styled(word.clone(), accent)];
        if let Some(model) = model {
            spans.push(RSpan::raw(gap.clone()));
            spans.push(RSpan::raw(model.to_owned()));
        }
        if let Some(effort) = effort {
            spans.push(RSpan::raw(gap.clone()));
            spans.push(RSpan::styled(effort.to_owned(), dim));
        }
        spans
    };
    let right = |with_share: bool, with_cost: bool| {
        let mut spans: Row = Vec::new();
        if with_share && counted {
            let (share, token) = if unknown {
                (format!("{} tokens", view::tokens(totals.input + totals.cache_read + totals.cache_write)), Token::Dim)
            } else if percent >= 90 {
                (format!("{percent}% context"), Token::Err)
            } else if percent >= 70 {
                (format!("{percent}% context"), Token::Warn)
            } else {
                (format!("{percent}% context"), Token::Dim)
            };
            spans.push(RSpan::styled(share, parts::style_at(token, depth)));
        }
        if with_cost {
            if !spans.is_empty() {
                spans.push(RSpan::styled(SEP, dim));
            }
            spans.push(RSpan::styled(cost.clone(), dim));
        }
        spans
    };
    let join = |mut left: Row, right: Row| {
        if !right.is_empty() {
            let gap = width.saturating_sub(parts::spans_width(&left) + parts::spans_width(&right));
            left.push(RSpan::raw(" ".repeat(gap)));
            left.extend(right);
        }
        RLine::from(left)
    };

    // the cost goes first, then the effort, then the share
    for (with_effort, with_cost, with_share) in [(true, true, true), (true, false, true), (false, false, true), (false, false, false)] {
        let left = left(model.as_deref(), effort.as_deref().filter(|_| with_effort));
        let right = if ran { right(with_share, with_cost) } else { Vec::new() };
        let right_width = if right.is_empty() { 0 } else { parts::spans_width(&right) + usize::from(space::GAP_CELL) };
        if parts::spans_width(&left) + right_width <= width {
            return join(left, right);
        }
    }
    // last, the model is shortened in the middle
    let head = width_of(&word) + usize::from(space::GAP_CELL);
    match model {
        Some(model) if width > head => RLine::from(left(Some(&parts::cut_middle(&model, width - head).text), None)),
        _ => RLine::from(RSpan::styled(parts::cut_end(&word, width).text, accent)),
    }
}

/// The row under the box, `width` columns of text: the name, the folder and the branch at the left, the running work and `/ commands` at the right.
pub fn foot_row(app: &App, width: u16) -> RLine<'static> {
    foot_row_at(app, width, theme::depth())
}

/// The ways the folder is shown, the longest first: whole, then without its front parts.
fn path_candidates(path: &str) -> Vec<String> {
    let mut out = vec![path.to_owned()];
    for (i, c) in path.char_indices() {
        if i > 0 && (c == '/' || c == '\\') && i + c.len_utf8() < path.len() {
            out.push(format!("{}{}", parts::ELLIPSIS, &path[i..]));
        }
    }
    out
}

/// The folder and the branch (as `:branch`) in `room` columns: the folder loses its front parts first, then the branch is cut.
fn fit_foot(path: &str, branch: Option<&str>, room: usize) -> Option<(String, String)> {
    let candidates = path_candidates(path);
    let tail = branch.map(|b| format!(":{b}")).unwrap_or_default();
    if let Some(p) = candidates.iter().find(|p| width_of(p) + width_of(&tail) <= room) {
        return Some((p.clone(), tail));
    }
    let branch = branch?;
    candidates.iter().find_map(|p| {
        let left = room.checked_sub(width_of(p) + 1)?;
        (left >= BRANCH_MIN).then(|| (p.clone(), format!(":{}", parts::cut_end(branch, left).text)))
    })
}

/// The left part of the foot row in `room` columns: the name goes only when the folder and the branch are down to their least.
fn foot_left(name: Option<&str>, path: &str, branch: Option<&str>, room: usize, dim: RStyle) -> Row {
    let named = name.map(|n| (n, width_of(n) + width_of(SEP)));
    for lead in named.into_iter().map(Some).chain(std::iter::once(None)) {
        let Some(left) = room.checked_sub(lead.map_or(0, |(_, w)| w)) else {
            continue;
        };
        if let Some((p, b)) = fit_foot(path, branch, left) {
            let mut out = Row::new();
            if let Some((n, _)) = lead {
                out.push(RSpan::styled(n.to_owned(), RStyle::default().add_modifier(Modifier::BOLD)));
                out.push(RSpan::styled(SEP, dim));
            }
            out.push(RSpan::styled(format!("{p}{b}"), dim));
            return out;
        }
    }
    let all = format!("{path}{}", branch.map(|b| format!(":{b}")).unwrap_or_default());
    vec![RSpan::styled(parts::cut_start(&all, room).text, dim)]
}

// [SOT:tui:foot-row] the row under the box: name, folder and branch; the running work and `/ commands`
/// [`foot_row`] for a colour depth.
fn foot_row_at(app: &App, width: u16, depth: Depth) -> RLine<'static> {
    let width = usize::from(width);
    let dim = parts::style_at(Token::Dim, depth);
    let cwd = app
        .welcome_info
        .as_ref()
        .map(|w| w.cwd.clone())
        .filter(|cwd| !cwd.is_empty())
        .unwrap_or_else(|| app.project.clone());
    let branch = app.branch.as_deref().filter(|b| !b.is_empty());
    let name = app.notes.get("session.name").map(String::as_str).filter(|n| !n.is_empty());
    let counts = activity::counts(app);
    let mut right: Row = Vec::new();
    if !counts.is_empty() {
        right.push(RSpan::styled(counts, dim));
        right.push(RSpan::styled(" ctrl+t", dim));
        right.push(RSpan::raw("   "));
    }
    right.push(RSpan::raw("/"));
    right.push(RSpan::styled(" commands", dim));
    let right_w = parts::spans_width(&right);
    let room = width.saturating_sub(right_w + usize::from(space::GAP_CELL));
    let mut spans = foot_left(name, &cwd, branch, room, dim);
    let gap = width.saturating_sub(parts::spans_width(&spans) + right_w);
    spans.push(RSpan::raw(" ".repeat(gap)));
    spans.extend(right);
    RLine::from(spans)
}

#[cfg(test)]
mod live_rows {
    use super::*;
    use crate::tui::tests::{app, started_with, turn_ended, turn_started, usage};
    use crate::tui::welcome::Welcome;

    fn text(line: &RLine<'static>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// An app after one turn of `model`; `tokens` tells whether a usage report came in.
    fn ran(model: &str, tokens: bool) -> App {
        let mut a = app();
        a.set_welcome(Some(Welcome { version: "0.3.2".into(), model: None, effort: None, cwd: "~/shop-api".into(), git: None }));
        a.on_event(&started_with(Some(model), Some("high")));
        a.on_event(&turn_started());
        a.on_event(&turn_ended());
        if tokens {
            a.on_event(&usage(38_000, 62_000, 0.18, 0.05, model));
        }
        a
    }

    #[test]
    fn the_share_waits_for_a_counted_token() {
        let failed = text(&meta_row(&ran("acme/model-large1", false), 100));
        assert!(!failed.contains('%') && !failed.contains("context"), "no share before a token was counted: {failed:?}");
        assert!(failed.trim_end().ends_with("$0.00"), "only the cost at the right: {failed:?}");
        let counted = text(&meta_row(&ran("acme/model-large1", true), 100));
        assert!(counted.trim_end().ends_with("5% context \u{b7} $0.18"), "a counted token brings the share back: {counted:?}");
        assert!(counted.contains("Manual  model-large1  high"), "two blank columns between the parts: {counted:?}");
    }

    #[test]
    fn a_long_name_gives_up_the_effort_then_the_share_then_its_middle() {
        let name = "deepseek-v4-long-model-name-for-the-retry-client";
        let a = ran(name, true);
        let wide = text(&meta_row(&a, 70));
        assert!(!wide.contains("high") && wide.contains("5% context") && wide.contains(name), "the effort goes first: {wide:?}");
        let no_share = text(&meta_row(&a, 60));
        assert!(!no_share.contains("context") && no_share.contains(name), "the share goes second: {no_share:?}");
        let cut = text(&meta_row(&a, 50));
        let last = &name[name.len() - 28..];
        assert!(cut.starts_with("Manual  deepseek-v4-l\u{2026}"), "the first third stays: {cut:?}");
        assert!(cut.ends_with(last), "the end of the name stays: {cut:?}");
        assert!(width_of(&cut) <= 50, "{cut:?}");
    }
}
