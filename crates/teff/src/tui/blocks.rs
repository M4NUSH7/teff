//! The transcript of the full-frame screen as a store of blocks, laid out per width (43-01).

#![allow(dead_code, reason = "the cache counters are read by the frozen test only")]

use std::path::Path;
use std::time::Instant;

use ratatui::style::{Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{BarPart, ContextCategory as Cat, ContextReport, StatsTone};

use super::app::App;
use super::block::{Block, Gutter, NoteTone, SinkRef, UserState};
use super::marks::{self, Mark};
use super::parts::{self, Ctx};
use super::space;
use super::theme::{self, Depth, Token};
use super::view;
use super::{context_grid, orb, palette, welcome};
use crate::transcript::{Line, LineKind, Span, Style, diff_blocks, intro_blocks, md_blocks, shell_blocks};

/// The widths whose rows the store keeps before dropping the least recently used one.
const MAX_WIDTHS: usize = 4;

/// Columns before every text of the conversation; the markers stand in them.
pub const GUTTER: u16 = space::TEXT;

/// The words at the right of a message that waits for its turn.
const QUEUED: &str = "queued, sent when this answer ends";
/// The words at the right of a command that waits for its turn.
const QUEUED_COMMAND: &str = "queued, runs when this answer ends";

/// What the builder puts before the first row of a tool result, and before the later rows.
const RESULT_LEAD: &str = "  \u{23bf}  ";
const RESULT_MORE: &str = "     ";

/// What the inline code rows start with; the full screen draws one indent instead.
const CODE_EDGE: &str = "\u{2502} ";

type MarkedRow = (Option<Mark>, Vec<RSpan<'static>>);

fn u(n: u16) -> usize {
    usize::from(n)
}

fn span_blank(span: &Span) -> bool {
    span.text.trim().is_empty()
}

fn line_is_blank(line: &Line) -> bool {
    line.spans.iter().all(span_blank)
}

fn trim_blank_lines(lines: &mut Vec<Line>) {
    let Some(start) = lines.iter().position(|l| !line_is_blank(l)) else {
        lines.clear();
        return;
    };
    let end = lines
        .iter()
        .rposition(|l| !line_is_blank(l))
        .map_or(start + 1, |i| i + 1);
    lines.truncate(end);
    lines.drain(..start);
}

fn styled_span(span: &Span, depth: Depth) -> RSpan<'static> {
    RSpan::styled(span.text.clone(), palette::style_at(span.style, depth))
}

fn orb_gutter() -> Vec<Span> {
    let mut spans = orb::still();
    spans.push(Span::plain(" "));
    spans
}

fn strip_gutter(text: &str) -> &str {
    let gutter = usize::from(GUTTER);
    let mut used = 0;
    for (i, c) in text.char_indices() {
        if used >= gutter {
            return &text[i..];
        }
        let mut buf = [0u8; 4];
        used += view::width_of(c.encode_utf8(&mut buf));
    }
    ""
}

/// The columns of text in a block of `frame` columns: the gap at the right, the limit of the prose.
fn text_cols(frame: usize) -> usize {
    parts::prose_width(frame)
}

fn mark_span(mark: Mark, ctx: Ctx) -> RSpan<'static> {
    let (glyph, token) = marks::mark(mark, ctx.plain);
    RSpan::styled(glyph, parts::style_at(token, ctx.depth))
}

/// `rows` with the gutter before each; `first` is the mark of the first row.
fn gutter_rows(rows: Vec<Vec<RSpan<'static>>>, first: Option<Mark>, ctx: Ctx) -> Vec<RLine<'static>> {
    rows.into_iter()
        .enumerate()
        .map(|(i, row)| {
            let mut spans = parts::gutter_at(if i == 0 { first } else { None }, ctx);
            spans.extend(row);
            RLine::from(spans)
        })
        .collect()
}

// ---- wrapping with styles ----

fn group(cells: Vec<(char, RStyle)>) -> Vec<RSpan<'static>> {
    let mut out: Vec<RSpan<'static>> = Vec::new();
    let mut run = String::new();
    let mut style = RStyle::default();
    for (c, s) in cells {
        if !run.is_empty() && s != style {
            out.push(RSpan::styled(std::mem::take(&mut run), style));
        }
        style = s;
        run.push(c);
    }
    if !run.is_empty() {
        out.push(RSpan::styled(run, style));
    }
    out
}

/// `spans` in rows of at most `width` columns, broken by `parts::wrap_at`, every character in its own style.
fn wrap_rat(spans: &[RSpan<'static>], width: usize) -> Vec<Vec<RSpan<'static>>> {
    let mut flat: Vec<(char, RStyle)> = Vec::new();
    for span in spans {
        for c in span.content.chars() {
            if c == '\t' {
                flat.extend(std::iter::repeat_n((' ', span.style), 4));
            } else if c == '\n' || !c.is_control() {
                flat.push((c, span.style));
            }
        }
    }
    let text: String = flat.iter().map(|(c, _)| *c).collect();
    let mut at = 0;
    parts::wrap_at(&text, width)
        .into_iter()
        .map(|row| {
            let mut cells: Vec<(char, RStyle)> = Vec::new();
            for c in row.chars() {
                while at < flat.len() && flat[at].0 != c {
                    at += 1;
                }
                if let Some(cell) = flat.get(at) {
                    cells.push(*cell);
                    at += 1;
                }
            }
            group(cells)
        })
        .collect()
}

// [SOT:tui:user-block] rows of a message the user sent, on the raised surface with a bar
/// The rows of a message the user sent, at `width` columns; `agent` names the agent it went to.
pub fn user_rows(text: &str, agent: Option<&str>, width: u16) -> Vec<RLine<'static>> {
    user_rows_at(text, agent, width, theme::depth())
}

/// [`user_rows`] for a colour depth.
pub fn user_rows_at(text: &str, agent: Option<&str>, width: u16, depth: Depth) -> Vec<RLine<'static>> {
    user_block(text, agent, UserState::Sent, width, Ctx { depth, plain: marks::plain() })
}

fn user_block(text: &str, agent: Option<&str>, state: UserState, width: u16, ctx: Ctx) -> Vec<RLine<'static>> {
    let cols = u(width);
    let tw = text_cols(cols);
    let bar = match (state, agent) {
        (UserState::Queued, _) => Token::Faint,
        (_, Some(_)) => Token::Agent,
        (_, None) => Token::Path,
    };
    let dim = parts::style_at(Token::Dim, ctx.depth);
    let mut rows: Vec<Vec<RSpan<'static>>> = Vec::new();
    if let Some(name) = agent {
        rows.push(vec![RSpan::styled(format!("to {name}"), dim)]);
    }
    for line in text.split('\n') {
        for row in view::wrap(&[Span::plain(line)], tw) {
            rows.push(row.iter().map(|s| styled_span(s, ctx.depth)).collect());
        }
    }
    if state == UserState::Queued {
        let words = vec![RSpan::styled(if text.starts_with('/') { QUEUED_COMMAND } else { QUEUED }, dim)];
        let room = parts::spans_width(&words) + 1;
        match rows.pop() {
            Some(last) if parts::spans_width(&last) + room <= tw => rows.push(parts::spread(last, words, tw)),
            Some(last) => {
                rows.push(last);
                rows.push(parts::spread(Vec::new(), words, tw));
            }
            None => rows.push(parts::spread(Vec::new(), words, tw)),
        }
    }
    parts::block_at(rows, bar, Token::Raised, cols, ctx)
}

// ---- tool rows ----

fn starts_tool(spans: &[Span]) -> bool {
    spans.first().is_some_and(|s| s.text.starts_with(['\u{25cf}', '\u{25d0}']))
}

fn line_starts_tool(line: &Line) -> bool {
    starts_tool(&line.spans)
}

/// The mark of a dot the builder drew: its glyph and its colour name the state.
fn dot_mark(dot: &Span) -> Mark {
    if dot.text.starts_with('\u{25d0}') {
        return Mark::Running;
    }
    match dot.style {
        Style::Ok => Mark::Done,
        Style::Err => Mark::DoneFailed,
        Style::Warn => Mark::Refused,
        _ => Mark::Info,
    }
}

/// The words of a result without the target it repeats (`notes.txt (3 lines)` reads `3 lines`) and `1 lines` as `1 line`
fn result_words(text: &str, target: &str) -> Option<String> {
    let mut words = text.trim();
    if !target.is_empty() {
        if words == target {
            return None;
        }
        if let Some(rest) = words.strip_prefix(target).filter(|r| r.starts_with([' ', '(']))
            && !rest.trim().is_empty()
        {
            let rest = rest.trim();
            words = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')).unwrap_or(rest);
        }
    }
    Some(match words.strip_prefix("1 lines") {
        Some(more) => format!("1 line{more}"),
        None => words.to_owned(),
    })
}

/// The cells right of the target: counts, the reason, the time, each after a gap of the table.
fn tail_cells(tail: &[Span], target: &str) -> Vec<Span> {
    let gap = " ".repeat(u(space::GAP_CELL));
    let mut out = Vec::new();
    let mut at = 0;
    while at < tail.len() {
        let counts = tail.get(at..at + 4).is_some_and(|c| {
            c[0].text == " "
                && c[1].text.starts_with('+')
                && c[1].style == Style::Ok
                && c[2].text == " "
                && c[3].text.starts_with('\u{2212}')
                && c[3].style == Style::Err
        });
        if counts {
            out.push(Span::plain(gap.clone()));
            out.push(tail[at + 1].clone());
            out.push(Span::plain(" "));
            out.push(tail[at + 3].clone());
            at += 4;
            continue;
        }
        let text = tail[at].text.trim_start();
        if !text.is_empty()
            && let Some(words) = result_words(text, target)
        {
            out.push(Span::plain(gap.clone()));
            out.push(Span::new(words, tail[at].style));
        }
        at += 1;
    }
    out
}

/// A tool head of the builder read into its parts.
struct Head {
    mark: Mark,
    /// `Name  target  cells` as spans.
    spans: Vec<Span>,
    /// The words of the target as the builder wrote them.
    target: String,
}

/// The target of a file tool has the path colour; the target of a shell command is plain.
fn target_spans(name: &[Span], target: &[Span]) -> Vec<Span> {
    let words: String = target.iter().map(|s| s.text.as_str()).collect();
    match name.last().map(|n| n.text.to_lowercase()).as_deref() {
        Some("read" | "edit" | "write") => vec![Span::new(words, Style::Path)],
        Some("shell") => vec![Span::plain(words)],
        _ => target.to_vec(),
    }
}

// [SOT:tui:tool-row] the head of a tool as name, target and result in the columns of the table, whatever state it is in
/// A tool head of the builder (`● Name(target) +a −r reason`) as its mark and the spans `Name  target  cells`.
fn read_head(line: &Line) -> Option<Head> {
    read_spans(&line.spans)
}

/// [`read_head`] for the spans of a head: a running tool has no line of its own yet.
fn read_spans(spans: &[Span]) -> Option<Head> {
    let dot = spans.first()?;
    if !starts_tool(spans) || dot.text.chars().count() != 1 || spans.get(1)?.text != " " {
        return None;
    }
    let name_at = spans
        .iter()
        .enumerate()
        .skip(2)
        .find(|(_, s)| s.style == Style::Bold)
        .map(|(i, _)| i)?;
    let name = &spans[2..=name_at];
    let mut out: Vec<Span> = name.to_vec();
    let rest = &spans[name_at + 1..];
    let (target, tail) = match rest.first() {
        Some(open) if open.text == "(" => {
            let close = rest.iter().rposition(|s| s.text == ")" && s.style == Style::Plain)?;
            (&rest[1..close], &rest[close + 1..])
        }
        _ => (&rest[..0], rest),
    };
    let words: String = target.iter().map(|s| s.text.as_str()).collect();
    if !target.is_empty() {
        out.push(Span::plain(" ".repeat(u(space::GAP_CELL))));
        out.extend(target_spans(name, target));
    }
    out.extend(tail_cells(tail, &words));
    Some(Head { mark: dot_mark(dot), spans: out, target: words })
}

/// The spans of `line` after `lead`, when it starts with it.
fn after(line: &Line, lead: &str) -> Option<Vec<Span>> {
    let first = line.spans.first()?;
    let rest = first.text.strip_prefix(lead)?;
    let mut spans = vec![Span::new(rest, first.style)];
    spans.extend(line.spans[1..].iter().cloned());
    Some(spans)
}

fn strip_lead(mut spans: Vec<Span>, lead: &str) -> Vec<Span> {
    if let Some(first) = spans.first_mut()
        && first.text.starts_with(lead)
    {
        first.text = first.text[lead.len()..].to_owned();
    }
    spans
}

/// The first span of a code row is the edge of the inline screen: one indent takes its place.
fn without_edge(mut spans: Vec<Span>) -> Vec<Span> {
    if let Some(first) = spans.first_mut()
        && first.text == CODE_EDGE
    {
        first.text = " ".repeat(u(space::GAP_CELL));
        first.style = Style::Plain;
    }
    spans
}

fn take_marker(line: &Line) -> (Option<Span>, Vec<Span>) {
    let Some(first) = line.spans.first() else {
        return (None, Vec::new());
    };
    let Some(ch) = first.text.chars().next() else {
        return (None, line.spans.clone());
    };
    if ch != '\u{25cf}' && ch != '\u{25d0}' {
        return (None, line.spans.clone());
    }
    let marker = Span::new(ch.to_string(), first.style);
    let rest = &first.text[ch.len_utf8()..];
    let mut spans = Vec::with_capacity(line.spans.len());
    if !rest.is_empty() {
        spans.push(Span::new(rest, first.style));
    }
    spans.extend(line.spans[1..].iter().cloned());
    if let Some(first) = spans.first_mut()
        && first.text.starts_with(' ')
    {
        first.text.remove(0);
    }
    if spans.first().is_some_and(|s| s.text.is_empty()) {
        spans.remove(0);
    }
    (Some(marker), spans)
}

/// `spans` wrapped to `tw` columns after the gutter, the mark on the first row.
fn spans_rows(spans: &[Span], marker: Option<Mark>, tw: usize, ctx: Ctx) -> Vec<RLine<'static>> {
    view::wrap(spans, tw)
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let mut out = parts::gutter_at(if i == 0 { marker } else { None }, ctx);
            out.extend(row.iter().map(|s| styled_span(s, ctx.depth)));
            RLine::from(out)
        })
        .collect()
}

/// One line that is not the head of a tool: plain text, a code row, a result left without its head.
fn plain_rows(line: &Line, tw: usize, ctx: Ctx) -> Vec<RLine<'static>> {
    let (marker, content) = take_marker(line);
    let content = match marker {
        Some(_) => content,
        None => without_edge(strip_lead(content, RESULT_LEAD)),
    };
    spans_rows(&content, marker.as_ref().map(dot_mark), tw, ctx)
}

/// The rows of a run of lines: each tool head with its result on its row, its later rows under it.
fn lines_rows(lines: &[Line], tw: usize, ctx: Ctx) -> Vec<RLine<'static>> {
    let mut out: Vec<RLine<'static>> = Vec::new();
    let mut failed = false;
    let mut at = 0;
    while at < lines.len() {
        let Some(Head { mark, spans: mut head, target }) = read_head(&lines[at]) else {
            out.extend(plain_rows(&lines[at], tw, ctx));
            at += 1;
            continue;
        };
        at += 1;
        let mut more: Vec<Vec<Span>> = Vec::new();
        if let Some(mut result) = lines.get(at).and_then(|l| after(l, RESULT_LEAD)) {
            if let Some(first) = result.first_mut() {
                first.text = result_words(&first.text, &target).unwrap_or_default();
            }
            if result.first().is_some_and(|s| !s.text.is_empty()) {
                if mark == Mark::DoneFailed {
                    more.push(result);
                } else {
                    head.push(Span::plain(" ".repeat(u(space::GAP_CELL))));
                    head.extend(result);
                }
            }
            at += 1;
            while let Some(rest) = lines.get(at).and_then(|l| after(l, RESULT_MORE)) {
                more.push(rest);
                at += 1;
            }
        }
        if failed {
            out.push(RLine::default());
        }
        failed = mark == Mark::DoneFailed;
        let spans: Vec<RSpan<'static>> = head.iter().map(|s| styled_span(s, ctx.depth)).collect();
        out.extend(gutter_rows(wrap_rat(&spans, tw), Some(mark), ctx));
        for rest in &more {
            out.extend(spans_rows(rest, None, tw, ctx));
        }
        while at < lines.len() && !line_starts_tool(&lines[at]) {
            out.extend(plain_rows(&lines[at], tw, ctx));
            at += 1;
        }
    }
    out
}

// [SOT:tui:live-rows] the running tools and the growing text of the full screen, in the columns of the ended rows
/// The live rows of the full screen at `width` columns: each running tool as its ended row stands (the mark, `Name  target  time`), then the newest rows of the text still being written from the text column
pub fn live_rows(app: &App, width: u16, now: Instant, limit: usize) -> Vec<RLine<'static>> {
    let ctx = Ctx::now();
    let tw = text_cols(u(width));
    let mut rows: Vec<RLine<'static>> = Vec::new();
    for (call, mut head) in app.shown().running().into_iter().take(limit) {
        if let Some(start) = app.call_started(&call) {
            head.push(Span::new(format!("  {}", view::elapsed(now.saturating_duration_since(start))), Style::Dim));
        }
        let Some(read) = read_spans(&head) else {
            continue;
        };
        let spans: Vec<RSpan<'static>> = read.spans.iter().map(|s| styled_span(s, ctx.depth)).collect();
        rows.extend(gutter_rows(wrap_rat(&spans, tw), Some(read.mark), ctx));
    }
    rows.truncate(limit);
    let shown = app.shown();
    let written: Vec<Vec<Span>> = if let Some(line) = shown.open_line() {
        vec![line.spans]
    } else if let Some(live) = shown.live() {
        live.split('\n').map(|l| vec![Span::plain(l)]).collect()
    } else {
        Vec::new()
    };
    let mut text: Vec<RLine<'static>> = Vec::new();
    for spans in &written {
        for row in view::wrap(spans, tw) {
            let mut out = vec![RSpan::raw(" ".repeat(u(GUTTER)))];
            out.extend(row.iter().map(|s| styled_span(s, ctx.depth)));
            text.push(RLine::from(out));
        }
    }
    let skip = text.len().saturating_sub(limit.saturating_sub(rows.len()));
    rows.extend(text.into_iter().skip(skip));
    rows
}

fn wrapped_block_rows(lines: &[Line], gutter: Gutter, content_width: usize, depth: Depth) -> Vec<RLine<'static>> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let orb_here = matches!(gutter, Gutter::Orb) && i == 0;
        let spans = without_edge(line.spans.clone());
        for (j, row) in view::wrap(&spans, content_width).into_iter().enumerate() {
            let mut spans: Vec<RSpan<'static>> = Vec::new();
            if orb_here && j == 0 {
                for s in orb_gutter() {
                    spans.push(styled_span(&s, depth));
                }
            } else {
                spans.push(RSpan::raw(" ".repeat(usize::from(GUTTER))));
            }
            spans.extend(row.iter().map(|s| styled_span(s, depth)));
            out.push(RLine::from(spans));
        }
    }
    out
}

// ---- the shell block ----

/// Puts `mark` in the mark column of a block row: it takes the place of the first blank column.
fn put_mark(line: &mut RLine<'static>, mark: Mark, ground: Token, ctx: Ctx) {
    if line.spans.len() < 2 || line.spans[1].content.chars().count() + 1 != u(space::TEXT) {
        return;
    }
    let bg = palette::surface_at(ground, ctx.depth);
    let glyph = mark_span(mark, ctx);
    let on = |style: RStyle| match bg {
        Some(color) => style.bg(color),
        None => style,
    };
    let blank = RSpan::styled(" ", on(RStyle::default()));
    line.spans[1] = RSpan::styled(glyph.content, on(glyph.style));
    line.spans.insert(2, blank);
}

fn shell_block(text: &str, hidden: bool, width: u16, ctx: Ctx) -> Vec<RLine<'static>> {
    let cols = u(width);
    let tw = text_cols(cols);
    let run = shell_blocks::shell_run(text, hidden);
    if run.command.is_none() && run.output.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<Vec<RSpan<'static>>> = Vec::new();
    if let Some(command) = &run.command {
        let right = run
            .end
            .as_deref()
            .map(|e| {
                let token = if e.trim() == "exit 0" { Token::Dim } else { Token::Err };
                vec![RSpan::styled(e.to_owned(), parts::style_at(token, ctx.depth))]
            })
            .unwrap_or_default();
        let room = if right.is_empty() { tw } else { tw.saturating_sub(parts::spans_width(&right) + 2) };
        let left = vec![
            RSpan::styled("! ", palette::style_at(Style::Shell, ctx.depth)),
            RSpan::styled(command.clone(), palette::style_at(Style::Bold, ctx.depth)),
        ];
        let mut wrapped = wrap_rat(&left, room.max(1));
        if !right.is_empty() {
            let first = wrapped.remove(0);
            wrapped.insert(0, parts::spread(first, right, tw));
        }
        rows.extend(wrapped);
    }
    let mut body: Vec<Vec<RSpan<'static>>> = Vec::new();
    for line in &run.output {
        for row in view::wrap(&line.spans, tw) {
            body.push(row.iter().map(|s| styled_span(s, ctx.depth)).collect());
        }
    }
    if run.command.is_some() && !body.is_empty() {
        rows.push(Vec::new());
    }
    rows.extend(body);
    let mut lines = parts::block_at(rows, Token::Shell, Token::Panel, cols, ctx);
    let running = run.command.is_some() && run.end.is_none();
    let pad = if palette::surface_at(Token::Panel, ctx.depth).is_some() { u(space::PAD) } else { 0 };
    if running && let Some(first) = lines.get_mut(pad) {
        put_mark(first, Mark::Running, Token::Panel, ctx);
    }
    lines
}

// ---- notes ----

/// `text` with the commands in the colour of paths: the words between backticks (the ticks gone) and the words that start with `/`.
fn inline(text: &str, ctx: Ctx) -> Vec<RSpan<'static>> {
    let path = parts::style_at(Token::Path, ctx.depth);
    let mut out = Vec::new();
    for (i, piece) in text.split('`').enumerate().filter(|(_, piece)| !piece.is_empty()) {
        if i % 2 == 1 {
            out.push(RSpan::styled(piece.to_owned(), path));
        } else {
            out.extend(slash_words(piece, path));
        }
    }
    out
}

/// `text` with each `/command` in `style`; a comma or a stop after it stays plain.
fn slash_words(text: &str, style: RStyle) -> Vec<RSpan<'static>> {
    let mut out = Vec::new();
    let mut plain = String::new();
    for word in text.split_inclusive(' ') {
        let core = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        let command = core.strip_prefix('/').is_some_and(|name| {
            name.chars().next().is_some_and(char::is_alphabetic) && name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        });
        if command {
            if !plain.is_empty() {
                out.push(RSpan::raw(std::mem::take(&mut plain)));
            }
            out.push(RSpan::styled(core.to_owned(), style));
            plain.push_str(&word[core.len()..]);
        } else {
            plain.push_str(word);
        }
    }
    if !plain.is_empty() {
        out.push(RSpan::raw(plain));
    }
    out
}

/// True for a text that is one file path: no blank in it, and a separator or a `~` to start.
fn names_a_file(text: &str) -> bool {
    !text.contains(char::is_whitespace) && (text.contains(['/', '\\']) || text.starts_with('~'))
}

/// The reason of a note: a file path in the path colour with the home folder as `~`, else dim words.
fn why_spans(why: &str, ctx: Ctx) -> Vec<RSpan<'static>> {
    if names_a_file(why) {
        let shown = welcome::tilde(Path::new(why), std::env::home_dir().as_deref());
        return vec![RSpan::styled(shown, parts::style_at(Token::Path, ctx.depth))];
    }
    vec![RSpan::styled(why.to_owned(), parts::style_at(Token::Dim, ctx.depth))]
}

// [SOT:tui:note-block] what happened, why and the next step: a mark, the words in the text column, no bar
fn note_block(tone: NoteTone, what: &str, why: &str, next: &str, width: u16, ctx: Ctx) -> Vec<RLine<'static>> {
    let tw = text_cols(u(width));
    let mark = match tone {
        NoteTone::Ok => Mark::Done,
        NoteTone::Warn => Mark::Refused,
        NoteTone::Wait => Mark::Paused,
        NoteTone::Err => Mark::Failed,
        NoteTone::Run => Mark::Running,
        NoteTone::Info => Mark::Info,
    };
    let dim = parts::style_at(Token::Dim, ctx.depth);
    let bold = RStyle::default().add_modifier(Modifier::BOLD);
    let mut out = gutter_rows(wrap_rat(&[RSpan::styled(what.to_owned(), bold)], tw), Some(mark), ctx);
    if !why.is_empty() {
        out.extend(gutter_rows(wrap_rat(&why_spans(why, ctx), tw), None, ctx));
    }
    if !next.is_empty() {
        let mut step = vec![RSpan::styled("Next  ", dim)];
        step.extend(inline(next, ctx));
        out.extend(gutter_rows(wrap_rat(&step, tw), None, ctx));
    }
    out
}

// ---- the context block ----

fn category_name(category: Cat) -> &'static str {
    match category {
        Cat::System => "system prompt",
        Cat::Tools => "tools",
        Cat::Instructions => "instructions",
        Cat::Vocabulary => "vocabulary (sot)",
        Cat::Memory => "memory",
        Cat::Messages => "messages",
        Cat::ToolResults => "tool results",
    }
}

fn category_tone(category: Cat) -> StatsTone {
    match category {
        Cat::System => StatsTone::Plain,
        Cat::Tools => StatsTone::Shell,
        Cat::Instructions => StatsTone::Path,
        Cat::Vocabulary => StatsTone::Ok,
        Cat::Memory => StatsTone::Warn,
        Cat::Messages => StatsTone::Agent,
        Cat::ToolResults => StatsTone::Number,
    }
}

fn category_tokens(report: &ContextReport, category: Cat) -> u64 {
    report
        .rows
        .iter()
        .filter(|row| row.category == category)
        .map(|row| row.tokens)
        .sum()
}

/// The context of the window: one bar of the parts, one legend row for each, the notes under them.
fn context_rows(report: &ContextReport, tw: usize, ctx: Ctx) -> Vec<RLine<'static>> {
    let window = report.window;
    if window == 0 {
        let mut lines = intro_blocks::context_lines(report, u16::try_from(tw).unwrap_or(u16::MAX));
        trim_blank_lines(&mut lines);
        return wrapped_block_rows(&lines, Gutter::None, tw, ctx.depth);
    }
    let dim = parts::style_at(Token::Dim, ctx.depth);
    let left = window.saturating_sub(report.used);
    let reserve = (((1.0 - f64::from(report.compact_at.clamp(0.0, 1.0))) * window as f64).round() as u64).min(left);
    let free = left.saturating_sub(reserve);
    let mut entries: Vec<(String, u64, StatsTone)> = Cat::ALL
        .iter()
        .map(|c| (category_name(*c).to_owned(), category_tokens(report, *c), category_tone(*c)))
        .collect();
    entries.push(("free".to_owned(), free, StatsTone::Line));
    entries.push((format!("reserve (compact at {:.0}%)", report.compact_at * 100.0), reserve, StatsTone::Dim));
    let bar_parts: Vec<BarPart> = entries
        .iter()
        .map(|(label, tokens, tone)| BarPart {
            label: label.clone(),
            tokens: *tokens,
            permille: u16::try_from(tokens.saturating_mul(1000) / window).unwrap_or(1000),
            tone: *tone,
        })
        .collect();
    let label_width = entries.iter().map(|(label, _, _)| label.chars().count()).max().unwrap_or(0);
    let mut rows: Vec<MarkedRow> = vec![(
        None,
        vec![
            RSpan::styled("Context", RStyle::default().add_modifier(Modifier::BOLD)),
            RSpan::styled(
                format!(
                    " {} \u{b7} {} of {} tokens ({:.0}%)",
                    report.model,
                    context_grid::number(report.used),
                    context_grid::number(window),
                    100.0 * report.used as f64 / window as f64
                ),
                dim,
            ),
        ],
    )];
    let mut bar_row: Vec<MarkedRow> = vec![(None, parts::bar_at(&bar_parts, tw, ctx))];
    let mut legend: Vec<MarkedRow> = Vec::new();
    for (i, (label, tokens, tone)) in entries.iter().enumerate() {
        legend.push((
            Some(Mark::Legend(parts::tone_token(*tone))),
            vec![
                RSpan::raw(format!("{label:<label_width$} {:>5}", context_grid::number(*tokens))),
                RSpan::styled(format!(" {:>5.1}%", 100.0 * *tokens as f64 / window as f64), dim),
            ],
        ));
        if let Some(category) = Cat::ALL.get(i) {
            for note in report
                .rows
                .iter()
                .filter(|row| row.category == *category)
                .filter_map(|row| row.note.as_deref())
            {
                legend.push((None, vec![RSpan::styled(format!("  {note}"), dim)]));
            }
        }
    }
    let remaining = (f64::from(report.compact_at) * window as f64 - report.used as f64).max(0.0) as u64;
    let suffix = if remaining == 0 {
        "compaction due".to_owned()
    } else {
        format!("compaction in about {} tokens", context_grid::number(remaining))
    };
    legend.push((
        None,
        vec![RSpan::styled(
            format!(
                "cached prefix {} (system, tools, instructions) \u{b7} {suffix}",
                context_grid::number(report.cached_prefix)
            ),
            dim,
        )],
    ));
    rows.append(&mut bar_row);
    rows.append(&mut legend);
    let mut out = Vec::new();
    for (i, (mark, row)) in rows.into_iter().enumerate() {
        if i == 1 {
            out.extend(gutter_rows(vec![row], None, ctx));
        } else {
            out.extend(gutter_rows(wrap_rat(&row, tw), mark, ctx));
        }
    }
    out
}

/// The rows of every block at one width.
struct Cached {
    width: u16,
    used: u64,
    blocks: Vec<Vec<RLine<'static>>>,
    rows: Vec<RLine<'static>>,
    last: Option<Kind>,
}

impl Cached {
    fn new(width: u16, used: u64) -> Cached {
        Cached {
            width,
            used,
            blocks: Vec::new(),
            rows: Vec::new(),
            last: None,
        }
    }
}

// [SOT:tui:blocks] the blocks of one session and their rows, cached for at most four widths
#[derive(Default)]
pub struct Store {
    blocks: Vec<Block>,
    laid: usize,
    cache: Vec<Cached>,
    tick: u64,
    pause_at: Option<usize>,
}

impl Store {
    pub fn new() -> Store {
        Store::default()
    }

    /// Adds a block; it is never changed afterwards.
    pub fn push(&mut self, block: Block) {
        self.blocks.push(block);
    }

    /// Rewrites the words of the last short-pause note to `Paused for <seconds> s`.
    pub fn set_paused_seconds(&mut self, seconds: i64) {
        let next = format!("Paused for {seconds} s");
        for block in self.blocks.iter_mut().rev() {
            if let Block::Note { what, .. } = block
                && what.starts_with("Paused for ")
            {
                if *what != next {
                    what.clone_from(&next);
                    self.cache.clear();
                }
                break;
            }
        }
    }

    /// Rewrites the words of the note at `at` and clears the cache.
    pub fn set_note(&mut self, at: usize, tone: NoteTone, what: &str, why: &str, next: &str) {
        let Some(Block::Note { tone: t, what: w, why: y, next: n, .. }) = self.blocks.get_mut(at) else {
            return;
        };
        if *t == tone && w.as_str() == what && y.as_str() == why && n.as_str() == next {
            return;
        }
        *t = tone;
        w.clear();
        w.push_str(what);
        y.clear();
        y.push_str(why);
        n.clear();
        n.push_str(next);
        self.cache.clear();
    }

    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.cache.clear();
        self.pause_at = None;
    }

    /// True when every block is the welcome or blank lines.
    pub fn only_welcome(&self) -> bool {
        self.blocks.iter().all(|b| match b {
            Block::Welcome(_) => true,
            Block::Lines(lines) => lines.iter().all(line_is_blank),
            _ => false,
        })
    }

    /// Every row of every block at `width`, in order.
    pub fn rows(&mut self, width: u16) -> &[RLine<'static>] {
        &self.ensure(width).rows
    }

    /// The text of each row, the gutter left out and trailing spaces trimmed.
    pub fn plain(&mut self, width: u16) -> Vec<String> {
        self.rows(width)
            .iter()
            .map(|row| {
                let text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
                strip_gutter(&text).trim_end().to_owned()
            })
            .collect()
    }

    pub fn count(&mut self, width: u16) -> usize {
        self.rows(width).len()
    }

    /// The index of block `i`'s first row (the row count when `i >= len()`).
    pub fn row_of_block(&mut self, width: u16, i: usize) -> usize {
        self.ensure(width).blocks.iter().take(i).map(Vec::len).sum()
    }

    /// The block that owns `row`.
    pub fn block_of_row(&mut self, width: u16, row: usize) -> Option<usize> {
        let mut start = 0;
        for (i, block) in self.ensure(width).blocks.iter().enumerate() {
            start += block.len();
            if row < start {
                return Some(i);
            }
        }
        None
    }

    /// The blocks in order (frozen test of `ingest`).
    #[cfg(test)]
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Blocks laid out since `new` (cache assertions of the frozen test).
    #[cfg(test)]
    pub fn laid_out(&self) -> usize {
        self.laid
    }

    /// The cache entry of `width`, laying out the blocks it lacks.
    fn ensure(&mut self, width: u16) -> &mut Cached {
        self.tick += 1;
        if let Some(pos) = self.cache.iter().position(|c| c.width == width) {
            let tick = self.tick;
            let cached = &mut self.cache[pos];
            cached.used = tick;
            lay_out(&self.blocks, &mut self.laid, cached);
            return &mut self.cache[pos];
        }
        let tick = self.tick;
        self.cache.push(Cached::new(width, tick));
        if self.cache.len() > MAX_WIDTHS {
            let oldest = self
                .cache
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.used)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.cache.remove(oldest);
        }
        let pos = self
            .cache
            .iter()
            .position(|c| c.width == width)
            .unwrap_or(0);
        lay_out(&self.blocks, &mut self.laid, &mut self.cache[pos]);
        &mut self.cache[pos]
    }
}

/// What a block is for the blank rows between blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Tool,
    ToolFailed,
    Diff,
    CodeHead,
    Code,
    Row,
    Other,
}

fn kind_of(block: &Block) -> Kind {
    match block {
        Block::Lines(lines) => {
            let Some(first) = lines.iter().find(|l| !line_is_blank(l)) else {
                return Kind::Other;
            };
            if first.slot.is_some() {
                return Kind::Row;
            }
            if let Some(head) = read_head(first) {
                return if head.mark == Mark::DoneFailed { Kind::ToolFailed } else { Kind::Tool };
            }
            if line_starts_tool(first) {
                Kind::Tool
            } else if first.spans.first().is_some_and(|s| s.text == CODE_EDGE) {
                Kind::Code
            } else {
                Kind::Other
            }
        }
        Block::Diff { .. } => Kind::Diff,
        Block::CodeHeader { .. } => Kind::CodeHead,
        _ => Kind::Other,
    }
}

/// True when no blank row stands between the two: tool rows, a tool and its diff, a code header and its code.
fn joined(prev: Kind, kind: Kind) -> bool {
    matches!(
        (prev, kind),
        (Kind::Tool, Kind::Tool) | (Kind::Tool, Kind::Diff) | (Kind::CodeHead, Kind::Code) | (Kind::Row, Kind::Row)
    )
}

/// Lays out the blocks `cached` does not have yet and appends their rows.
fn lay_out(blocks: &[Block], laid: &mut usize, cached: &mut Cached) {
    for block in &blocks[cached.blocks.len()..] {
        let kind = kind_of(block);
        let mut rows = layout(block, cached.width);
        if rows.is_empty() {
            cached.blocks.push(rows);
            *laid += 1;
            continue;
        }
        if let Some(prev) = cached.last
            && !joined(prev, kind)
        {
            rows.insert(0, RLine::default());
        }
        cached.rows.extend(rows.iter().cloned());
        cached.last = Some(kind);
        cached.blocks.push(rows);
        *laid += 1;
    }
}

// [SOT:tui:layout] a pure function of the block and the width of the frame being drawn
pub fn layout(block: &Block, width: u16) -> Vec<RLine<'static>> {
    let ctx = Ctx::now();
    let depth = ctx.depth;
    let tw = text_cols(usize::from(width));
    let tw16 = u16::try_from(tw).unwrap_or(u16::MAX);
    match block {
        Block::Lines(lines) => {
            let mut lines = lines.clone();
            trim_blank_lines(&mut lines);
            if lines.is_empty() {
                return Vec::new();
            }
            lines_rows(&lines, tw, ctx)
        }
        Block::Markdown { src, kind, gutter } => {
            let mut lines = md_blocks::block_lines(src, *kind, tw16);
            trim_blank_lines(&mut lines);
            wrapped_block_rows(&lines, *gutter, tw, depth)
        }
        Block::CodeHeader { info, gutter } => {
            let Some((lang, file)) = md_blocks::header_parts(info) else {
                return Vec::new();
            };
            let left: Vec<RSpan<'static>> = file
                .map(|f| RSpan::styled(f, parts::style_at(Token::Path, depth)))
                .into_iter()
                .collect();
            let right: Vec<RSpan<'static>> = if lang.is_empty() {
                Vec::new()
            } else {
                vec![RSpan::styled(lang, parts::style_at(Token::Dim, depth))]
            };
            let mut spans: Vec<RSpan<'static>> = if matches!(gutter, Gutter::Orb) {
                orb_gutter().iter().map(|s| styled_span(s, depth)).collect()
            } else {
                vec![RSpan::raw(" ".repeat(u(space::TEXT)))]
            };
            spans.extend(parts::spread(left, right, tw));
            vec![RLine::from(spans)]
        }
        Block::Shell { text: shell, hidden } => shell_block(shell, *hidden, width, ctx),
        Block::Section { title } => {
            let lines = shell_blocks::section_rows(title, tw16);
            wrapped_block_rows(&lines, Gutter::None, tw, depth)
        }
        Block::Diff { input } => {
            let lines = diff_blocks::lines(input, tw16);
            wrapped_block_rows(&lines, Gutter::None, tw, depth)
        }
        Block::Welcome(_) => Vec::new(),
        Block::Context(report) => context_rows(report, tw, ctx),
        Block::Note { tone, what, why, next, .. } => note_block(*tone, what, why, next, width, ctx),
        Block::User { text: said, agent, state } => user_block(said, agent.as_deref(), *state, width, ctx),
    }
}

// [SOT:tui:ingest] swaps each marker line for its block and groups the plain lines
pub fn ingest(store: &mut Store, sink: &SinkRef, lines: Vec<Line>) {
    let mut rest = Vec::new();
    for line in lines {
        if line.kind == LineKind::Pause && let Some(id) = line.slot {
            for block in resolve(sink, std::mem::take(&mut rest)) {
                store.push(block);
            }
            let Some(block) = sink.borrow_mut().take(id) else { continue };
            if line.spans.is_empty() {
                let at = store.len();
                store.push(block);
                store.pause_at = Some(at);
            } else if let Block::Note { tone, what, why, next, .. } = block
                && let Some(at) = store.pause_at
            {
                store.set_note(at, tone, &what, &why, &next);
            }
        } else {
            rest.push(line);
        }
    }
    for block in resolve(sink, rest) {
        store.push(block);
    }
}

/// The blocks of `lines`, in order: each marker line is its block, plain lines in a row are one block.
pub fn resolve(sink: &SinkRef, lines: Vec<Line>) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut plain = Vec::new();
    for line in lines {
        let Some(id) = line.slot else {
            plain.push(line);
            continue;
        };
        if !plain.is_empty() {
            blocks.push(Block::Lines(std::mem::take(&mut plain)));
        }
        let Some(mut block) = sink.borrow_mut().take(id) else {
            continue;
        };
        let gutter = marker_gutter(&line);
        match &mut block {
            Block::Markdown { gutter: g, .. } | Block::CodeHeader { gutter: g, .. } => *g = gutter,
            _ => {}
        }
        blocks.push(block);
    }
    if !plain.is_empty() {
        blocks.push(Block::Lines(plain));
    }
    blocks
}

/// The gutter a marker line asks for: an orb when its text starts with a non-blank glyph.
fn marker_gutter(line: &Line) -> Gutter {
    match line.agent {
        None => Gutter::None,
        Some(_) => {
            let first = line.spans.first().map_or("", |s| s.text.as_str());
            if first.chars().all(|c| c == ' ') {
                Gutter::Blank
            } else {
                Gutter::Orb
            }
        }
    }
}

#[cfg(test)]
mod live_rows {
    use super::*;
    use crate::tui::tests::{app, tool};
    use crate::transcript::{LineKind, tool_head};
    use teff_core::protocol::Role;

    fn text(row: &RLine<'static>) -> String {
        row.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn rows_of(lines: Vec<Line>) -> Vec<RLine<'static>> {
        layout(&Block::Lines(lines), 100)
    }

    fn result(words: &str) -> Line {
        Line::new(LineKind::Status, vec![Span::new(format!("{RESULT_LEAD}{words}"), Style::Dim)])
    }

    fn ended(name: &str, target: &str, dot: Style, why: Option<&str>, words: Option<&str>) -> Vec<Line> {
        let mut head = tool_head("\u{25cf}", dot, "", name, target);
        if let Some(why) = why {
            head.push(Span::new(format!(" {why}"), Style::Err));
        }
        let mut lines = vec![Line::new(LineKind::Status, head)];
        lines.extend(words.map(result));
        lines
    }

    fn span_with<'a>(rows: &'a [RLine<'static>], needle: &str) -> &'a RSpan<'static> {
        rows.iter()
            .flat_map(|r| r.spans.iter())
            .find(|s| s.content.contains(needle))
            .unwrap_or_else(|| panic!("no span holds {needle:?}"))
    }

    #[test]
    fn a_result_does_not_repeat_the_target() {
        let rows = rows_of(ended("read", "notes.txt", Style::Ok, None, Some("notes.txt (3 lines)")));
        assert!(text(&rows[0]).trim_end().ends_with("Read  notes.txt  3 lines"), "{:?}", text(&rows[0]));
        let rows = rows_of(ended("read", "README.md", Style::Ok, None, Some("README.md (1 lines)")));
        assert!(text(&rows[0]).trim_end().ends_with("Read  README.md  1 line"), "{:?}", text(&rows[0]));
        let rows = rows_of(ended("shell", "cargo test retry", Style::Err, Some("cargo test retry (exit 3)"), None));
        let row = text(&rows[0]);
        assert!(row.trim_end().ends_with("Shell  cargo test retry  exit 3"), "{row:?}");
        let red = palette::style_at(Style::Err, theme::depth());
        assert_eq!(span_with(&rows, "exit 3").style, red, "the exit is red");
    }

    #[test]
    fn the_target_of_a_file_tool_has_the_path_colour_and_a_command_has_none() {
        let depth = theme::depth();
        for name in ["read", "edit", "write"] {
            let rows = rows_of(ended(name, "src/http/retry.rs", Style::Ok, None, None));
            assert_eq!(span_with(&rows, "src/http/retry.rs").style, palette::style_at(Style::Path, depth), "{name}");
        }
        let rows = rows_of(ended("shell", "cat notes.txt", Style::Ok, None, None));
        assert_eq!(span_with(&rows, "cat notes.txt").style, palette::style_at(Style::Plain, depth), "a command stays plain");
    }

    #[test]
    fn a_note_that_names_a_file_and_a_command_have_the_path_colour() {
        let home = std::env::home_dir();
        let path = home.as_ref().map_or_else(
            || "~/.teff/state/handoffs/notes.md".to_owned(),
            |h| h.join(".teff").join("state").join("handoffs").join("notes.md").display().to_string(),
        );
        let note = Block::Note {
            tone: NoteTone::Ok,
            what: "The notes for the next session are written".into(),
            why: path,
            next: "/new, then ask teff to read this file".into(),
            count: 1,
        };
        let rows = layout(&note, 100);
        let ink = parts::style_at(Token::Path, theme::depth());
        let file = span_with(&rows, "handoff");
        assert_eq!(file.style, ink, "the path has the path colour");
        assert!(file.content.starts_with('~'), "the home folder is written ~: {:?}", file.content);
        let command = span_with(&rows, "/new");
        assert_eq!((command.style, command.content.as_ref()), (ink, "/new"), "the command alone has the path colour");
    }

    #[test]
    fn a_running_tool_stands_in_the_columns_of_the_ended_row() {
        let mut a = app();
        a.on_event(&tool("c1", Role::Worker, None, "read", "src/http/retry.rs"));
        let rows = live_rows(&a, 100, Instant::now(), 8);
        let glyph = marks::mark(Mark::Running, marks::plain()).0;
        let want = format!(" {glyph} worker     Read  src/http/retry.rs  0s");
        assert_eq!(rows.len(), 1, "one running tool, one row");
        assert_eq!(text(&rows[0]).trim_end(), want);
    }
}
