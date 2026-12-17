//! The shared pieces of every screen of the full interface: blocks with a bar and a ground, the
//! text wrapper, the row of a list, tabs, the key row, the reading box and reader, buttons and
//! the context bar. Widths count terminal columns (the width function of `view`), never chars or
//! bytes. Every number comes from `space`, every mark from `marks`.

use std::cmp::Reverse;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use teff_core::protocol::{BarPart, Control, ControlKind, StatsTone};

use super::marks::{self, Mark};
use super::space::{self, Size};
use super::theme::{self, Depth, Token};
use super::{palette, view};

// [SOT:tui:parts] the shared pieces of every screen: block, wrap, list row, tabs, key row, reading box, buttons, bar

/// The sign of text that was shortened.
pub const ELLIPSIS: char = '\u{2026}';

/// The bar of a block and of the chosen row.
const BAR_GLYPH: &str = "\u{2503}";

/// What the pieces need to know about the terminal: the colour depth and the plain marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    pub depth: Depth,
    pub plain: bool,
}

impl Ctx {
    /// The depth and the marks of this process's terminal.
    pub fn now() -> Ctx {
        Ctx {
            depth: theme::depth(),
            plain: marks::plain(),
        }
    }
}

fn u(n: u16) -> usize {
    usize::from(n)
}

fn w(text: &str) -> usize {
    view::width_of(text)
}

fn cw(c: char) -> usize {
    let mut buf = [0u8; 4];
    w(c.encode_utf8(&mut buf))
}

/// The width of spans in terminal columns.
pub fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| w(&s.content)).sum()
}

// ---- styles ----

fn mono(token: Token) -> Modifier {
    match token {
        Token::Dim | Token::Faint | Token::Line => Modifier::DIM,
        Token::Err | Token::Shell => Modifier::BOLD,
        Token::Path => Modifier::UNDERLINED,
        _ => Modifier::empty(),
    }
}

/// The foreground style of a token at `depth`; without colour the modifiers of the palette.
pub fn style_at(token: Token, depth: Depth) -> Style {
    let mut style = Style::default();
    if let Some(color) = theme::color_at(token, depth, true) {
        style = style.fg(color);
    }
    if depth == Depth::None {
        style = style.add_modifier(mono(token));
    }
    style
}

/// The foreground style of a token at this terminal's depth.
pub fn style(token: Token) -> Style {
    style_at(token, theme::depth())
}

fn with_bg(style: Style, bg: Option<Color>) -> Style {
    match bg {
        Some(color) => style.bg(color),
        None => style,
    }
}

// ---- shortening ----

/// A text that was fitted to a width, and whether it had to be shortened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    pub text: String,
    pub shortened: bool,
}

fn head(text: &str, room: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        let n = cw(c);
        if used + n > room {
            break;
        }
        used += n;
        out.push(c);
    }
    out
}

fn tail(text: &str, room: usize) -> String {
    let mut used = 0;
    let mut out: Vec<char> = Vec::new();
    for c in text.chars().rev() {
        let n = cw(c);
        if used + n > room {
            break;
        }
        used += n;
        out.push(c);
    }
    out.into_iter().rev().collect()
}

fn whole(text: &str) -> Cut {
    Cut {
        text: text.to_owned(),
        shortened: false,
    }
}

/// `text` in `width` columns; when it is longer its end is replaced by the ellipsis.
pub fn cut_end(text: &str, width: usize) -> Cut {
    if w(text) <= width {
        return whole(text);
    }
    if width == 0 {
        return Cut {
            text: String::new(),
            shortened: true,
        };
    }
    Cut {
        text: format!("{}{ELLIPSIS}", head(text, width - 1)),
        shortened: true,
    }
}

/// `text` in `width` columns; when it is longer the first third and the last two thirds stay
/// with the ellipsis between them, so that two long names of one family stay different. Under 8
/// columns the end is cut.
pub fn cut_middle(text: &str, width: usize) -> Cut {
    if w(text) <= width {
        return whole(text);
    }
    if width < 8 {
        return cut_end(text, width);
    }
    let first = (width - 1) / 3;
    let last = width - 1 - first;
    Cut {
        text: format!("{}{ELLIPSIS}{}", head(text, first), tail(text, last)),
        shortened: true,
    }
}

/// `text` in `width` columns; when it is longer its front is replaced by the ellipsis (the end
/// of a typed value stays visible).
pub fn cut_start(text: &str, width: usize) -> Cut {
    if w(text) <= width {
        return whole(text);
    }
    if width == 0 {
        return Cut {
            text: String::new(),
            shortened: true,
        };
    }
    Cut {
        text: format!("{ELLIPSIS}{}", tail(text, width - 1)),
        shortened: true,
    }
}

/// `spans` in `width` columns, the end replaced by the ellipsis in the style of the span it cuts;
/// the flag tells whether anything was cut.
pub fn cut_spans(spans: Vec<Span<'static>>, width: usize) -> (Vec<Span<'static>>, bool) {
    if spans_width(&spans) <= width {
        return (spans, false);
    }
    if width == 0 {
        return (Vec::new(), true);
    }
    let mut left = width - 1;
    let mut out = Vec::new();
    for span in spans {
        let mut piece = String::new();
        let mut cutting = false;
        for c in span.content.chars() {
            let n = cw(c);
            if n > left {
                cutting = true;
                break;
            }
            left -= n;
            piece.push(c);
        }
        if cutting {
            piece.push(ELLIPSIS);
            out.push(Span::styled(piece, span.style));
            return (out, true);
        }
        out.push(Span::styled(piece, span.style));
    }
    (out, true)
}

/// `spans` clipped to `max` columns without a sign (a last guard for a straight edge).
fn clip(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let mut left = max;
    let mut out = Vec::new();
    for span in spans {
        if left == 0 {
            break;
        }
        let mut piece = String::new();
        let mut cutting = false;
        for c in span.content.chars() {
            let n = cw(c);
            if n > left {
                cutting = true;
                break;
            }
            left -= n;
            piece.push(c);
        }
        if !piece.is_empty() {
            out.push(Span::styled(piece, span.style));
        }
        if cutting {
            break;
        }
    }
    out
}

fn spread_flag(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> (Vec<Span<'static>>, bool) {
    let right_w = spans_width(&right);
    if right_w + 1 >= width {
        let (row, cut) = cut_spans(left, width);
        return (row, cut || right_w > 0);
    }
    let (mut row, cut) = cut_spans(left, width - right_w - 1);
    let gap = width - right_w - spans_width(&row);
    row.push(Span::raw(" ".repeat(gap)));
    row.extend(right);
    (row, cut)
}

/// `left` and `right` on one row of `width` columns, `right` flush right; the left part is
/// shortened first, the right part is dropped when it leaves no room.
pub fn spread(left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    spread_flag(left, right, width).0
}

// ---- wrapping ----

fn cells_of(line: &str) -> Vec<(char, usize)> {
    let mut out = Vec::new();
    for c in line.chars() {
        match c {
            '\t' => out.extend(std::iter::repeat_n((' ', 1), 4)),
            c if c.is_control() => {}
            c => out.push((c, cw(c))),
        }
    }
    out
}

fn row_text(cells: &[(char, usize)]) -> String {
    cells.iter().map(|(c, _)| *c).collect()
}

/// Where a row that starts at `start` and holds `cells[start..end]` at most is broken: at the
/// last space, else after the last `/`, `\`, `-` or `_`, else at the width. Returns the end of
/// the row and the start of the next one.
fn break_at(cells: &[(char, usize)], start: usize, end: usize) -> (usize, usize) {
    let first = (start..end).find(|&i| cells[i].0 != ' ').unwrap_or(end);
    if let Some(j) = (first + 1..=end).rev().find(|&j| cells[j].0 == ' ') {
        return (j, j);
    }
    if let Some(j) = (start + 1..=end)
        .rev()
        .find(|&j| matches!(cells[j - 1].0, '/' | '\\' | '-' | '_'))
    {
        return (j, j);
    }
    (end, end)
}

fn wrap_line(line: &str, width: usize, rows: &mut Vec<String>) {
    let cells = cells_of(line);
    if cells.is_empty() {
        rows.push(String::new());
        return;
    }
    let mut start = 0;
    while start < cells.len() {
        let mut end = start;
        let mut used = 0;
        while end < cells.len() && used + cells[end].1 <= width {
            used += cells[end].1;
            end += 1;
        }
        if end == start {
            end = start + 1;
        }
        if end >= cells.len() {
            rows.push(row_text(&cells[start..]));
            break;
        }
        let (stop, next) = break_at(&cells, start, end);
        rows.push(row_text(&cells[start..stop]).trim_end_matches(' ').to_owned());
        start = next;
        while start < cells.len() && cells[start].0 == ' ' {
            start += 1;
        }
    }
}

/// `text` in rows of at most `width` columns (at least 1). A row breaks at a space; a word that
/// does not fit breaks after a `/`, `\`, `-` or `_`; a name without any of them breaks at the
/// width. A wide character is never split, a zero-width one stays with the one before it, a tab
/// is four spaces and other control characters are dropped. A newline ends a row; an empty
/// text is one empty row. Nothing is ever cut: the rows hold every character of the text.
pub fn wrap_at(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        wrap_line(line.trim_end_matches('\r'), width, &mut rows);
    }
    rows
}

/// The columns of the text of a block of `width` columns: the width less the text column and
/// the right gap.
pub fn text_width(width: usize) -> usize {
    width.saturating_sub(u(space::TEXT) + u(space::GAP_R))
}

/// [`text_width`], at most as wide as the prose.
pub fn prose_width(width: usize) -> usize {
    text_width(width).min(u(space::PROSE))
}

// ---- marks and the gutter ----

fn mark_span(m: Mark, ctx: Ctx) -> Span<'static> {
    let (glyph, token) = marks::mark(m, ctx.plain);
    Span::styled(glyph, style_at(token, ctx.depth))
}

/// The first columns of a row without a bar: a blank column, the mark in its column and a blank
/// one, so that the text starts in the text column (the moving mark starts at column 0).
pub fn gutter(mark: Option<Mark>) -> Vec<Span<'static>> {
    gutter_at(mark, Ctx::now())
}

/// [`gutter`] for a terminal.
pub fn gutter_at(mark: Option<Mark>, ctx: Ctx) -> Vec<Span<'static>> {
    let text = u(space::TEXT);
    let Some(m) = mark else {
        return vec![Span::raw(" ".repeat(text))];
    };
    let lead = if m == Mark::Moving { 0 } else { u(space::MARK) };
    let span = mark_span(m, ctx);
    let used = lead + spans_width(std::slice::from_ref(&span));
    let mut out = Vec::new();
    if lead > 0 {
        out.push(Span::raw(" ".repeat(lead)));
    }
    out.push(span);
    out.push(Span::raw(" ".repeat(text.saturating_sub(used))));
    out
}

// ---- blocks ----

/// The rows of a block, each with the bar of the block in its first column and the ground from
/// the bar to the last column (`width` columns in all), without padding rows. Callers wrap the
/// text at [`text_width`]; a row that is wider is shortened with the ellipsis. Without colour
/// the ground is not painted and the rows are not filled.
pub fn bar_rows(rows: Vec<Vec<Span<'static>>>, bar: Token, ground: Token, width: usize) -> Vec<Line<'static>> {
    bar_rows_at(rows, bar, ground, width, Ctx::now())
}

/// [`bar_rows`] for a terminal.
pub fn bar_rows_at(
    rows: Vec<Vec<Span<'static>>>,
    bar: Token,
    ground: Token,
    width: usize,
    ctx: Ctx,
) -> Vec<Line<'static>> {
    let bg = palette::surface_at(ground, ctx.depth);
    let text = u(space::TEXT);
    rows.into_iter()
        .map(|content| {
            if width == 0 {
                return Line::default();
            }
            let (content, _) = cut_spans(content, width.saturating_sub(text));
            let gap = text.saturating_sub(1).min(width - 1);
            let mut spans = vec![
                Span::styled(BAR_GLYPH, with_bg(style_at(bar, ctx.depth), bg)),
                Span::styled(" ".repeat(gap), with_bg(Style::default(), bg)),
            ];
            for s in content {
                // a span with a ground of its own, like a button, keeps it
                let style = if s.style.bg.is_some() { s.style } else { with_bg(s.style, bg) };
                spans.push(Span::styled(s.content, style));
            }
            let used = spans_width(&spans);
            if bg.is_some() && used < width {
                spans.push(Span::styled(" ".repeat(width - used), with_bg(Style::default(), bg)));
            }
            Line::from(spans)
        })
        .collect()
}

/// A block: a blank padding row above and below `rows` and a bar on every row, the padding
/// rows too, over the ground. Without colour there is no ground and no padding row.
pub fn block(rows: Vec<Vec<Span<'static>>>, bar: Token, ground: Token, width: usize) -> Vec<Line<'static>> {
    block_at(rows, bar, ground, width, Ctx::now())
}

/// [`block`] for a terminal.
pub fn block_at(
    rows: Vec<Vec<Span<'static>>>,
    bar: Token,
    ground: Token,
    width: usize,
    ctx: Ctx,
) -> Vec<Line<'static>> {
    let pad = if palette::surface_at(ground, ctx.depth).is_some() {
        u(space::PAD)
    } else {
        0
    };
    let mut all: Vec<Vec<Span<'static>>> = Vec::new();
    all.extend(std::iter::repeat_n(Vec::new(), pad));
    all.extend(rows);
    all.extend(std::iter::repeat_n(Vec::new(), pad));
    bar_rows_at(all, bar, ground, width, ctx)
}

// ---- a row painted by columns ----

#[derive(Default)]
struct Canvas {
    items: Vec<(usize, Vec<Span<'static>>)>,
}

impl Canvas {
    fn put(&mut self, col: usize, spans: Vec<Span<'static>>) {
        self.items.push((col, spans));
    }

    /// The row in `width` columns: the items from left to right with blanks between them; an
    /// item that would overlap the one before it is dropped. `tint` is the style of the whole row.
    fn render(mut self, width: usize, tint: Option<Style>) -> Line<'static> {
        self.items.sort_by_key(|(col, _)| *col);
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut at = 0;
        for (col, spans) in self.items {
            if col >= width || col < at {
                continue;
            }
            if col > at {
                out.push(Span::raw(" ".repeat(col - at)));
                at = col;
            }
            let spans = clip(spans, width - at);
            at += spans_width(&spans);
            out.extend(spans);
        }
        if at < width {
            out.push(Span::raw(" ".repeat(width - at)));
        }
        if let Some(t) = tint {
            for span in &mut out {
                span.style = span.style.patch(t);
            }
        }
        Line::from(out)
    }
}

// ---- the row of a list ----

/// One text cell of a row: a text in a colour, bold or not, at least `pad` columns wide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub text: String,
    pub token: Token,
    pub bold: bool,
    pub pad: usize,
}

impl Cell {
    pub fn new(text: impl Into<String>, token: Token) -> Cell {
        Cell {
            text: text.into(),
            token,
            bold: false,
            pad: 0,
        }
    }

    /// A cell in the colour of the text.
    pub fn plain(text: impl Into<String>) -> Cell {
        Cell::new(text, Token::Text)
    }

    /// A dim cell.
    pub fn dim(text: impl Into<String>) -> Cell {
        Cell::new(text, Token::Dim)
    }

    pub fn bold(mut self) -> Cell {
        self.bold = true;
        self
    }

    /// The cell fills at least `cols` columns, so that the next cell stands in the same column in every row.
    pub fn padded(mut self, cols: usize) -> Cell {
        self.pad = cols;
        self
    }
}

fn cell_style(cell: &Cell, depth: Depth) -> Style {
    let s = style_at(cell.token, depth);
    if cell.bold { s.add_modifier(Modifier::BOLD) } else { s }
}

fn padded(text: &str, pad: usize) -> String {
    format!("{text}{}", " ".repeat(pad.saturating_sub(w(text))))
}

/// The width of the first column of a list whose longest label is `longest` columns, in a text
/// area of `tw` columns: the label, at most three fifths of the area.
pub fn first_col(longest: usize, tw: usize) -> usize {
    longest.min(tw * 3 / 5)
}

/// What stands at the right of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    /// Nothing.
    Empty,
    /// A value in the value column (the text of a control without a stop, or a plain value).
    Column(&'a str),
    /// A hint flush right.
    Hint(&'a str),
}

/// The columns of the rows of one panel: its width and the longest label among the rows that
/// have a control or a value (it sets the value column of a narrow panel).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub width: usize,
    pub longest: usize,
}

impl Grid {
    pub fn new(width: usize) -> Grid {
        Grid { width, longest: 0 }
    }

    pub fn with_longest(self, longest: usize) -> Grid {
        Grid { longest, ..self }
    }

    /// Columns between the two insets.
    pub fn tw(self) -> usize {
        self.width.saturating_sub(2 * u(space::IN))
    }

    /// True from 56 text columns: the toggle and slider show left of the value.
    pub fn wide(self) -> bool {
        self.tw() >= u(space::VALUE_WIDE_FROM)
    }

    /// The width of the value column.
    pub fn value_w(self) -> usize {
        space::value_w(self.tw(), self.longest)
    }

    /// The first column of the value, counted from the panel's first column.
    pub fn value_col(self) -> usize {
        u(space::IN) + self.tw().saturating_sub(self.value_w())
    }

    /// The column where a toggle or slider ends (one past its last): 4 before the value.
    pub fn track_end(self) -> usize {
        self.value_col().saturating_sub(u(space::TRACK))
    }
}

/// A row of a list, `width` columns, and whether any of its text was shortened (then the reading
/// box shows it whole).
#[derive(Clone, Debug)]
pub struct Shown {
    pub line: Line<'static>,
    pub shortened: bool,
}

fn label_spans(cells: &[Cell], room: usize, depth: Depth) -> (Vec<Span<'static>>, bool) {
    match cells {
        [] => (Vec::new(), false),
        [one] => {
            let cut = cut_middle(&one.text, room);
            (vec![Span::styled(cut.text, cell_style(one, depth))], cut.shortened)
        }
        [first, rest @ ..] => {
            let mut spans = vec![Span::styled(padded(&first.text, first.pad), cell_style(first, depth))];
            for c in rest {
                spans.push(Span::raw(" ".repeat(u(space::CELL))));
                spans.push(Span::styled(padded(&c.text, c.pad), cell_style(c, depth)));
            }
            cut_spans(spans, room)
        }
    }
}

fn track_spans(c: &Control, at: Option<usize>, ctx: Ctx) -> Vec<Span<'static>> {
    let d = ctx.depth;
    let rule = |t: Token| Span::styled("\u{2501}\u{2501}", style_at(t, d));
    let knob = |t: Token| Span::styled("\u{25cf}", style_at(t, d));
    if c.kind == ControlKind::Toggle {
        let on_at = c.stops.iter().position(|s| s.value == "true");
        let boolean = on_at.is_some() && c.stops.iter().any(|s| s.value == "false");
        let on = if boolean { at == on_at } else { at == Some(1) };
        let knob_token = match (boolean, on) {
            (true, true) => Token::Ok,
            (true, false) => Token::Dim,
            (false, _) => Token::Path,
        };
        return if on {
            vec![rule(if boolean { Token::Ok } else { Token::Faint }), knob(knob_token)]
        } else {
            vec![knob(knob_token), rule(Token::Faint)]
        };
    }
    let mut out = Vec::new();
    for i in 0..c.stops.len() {
        if i > 0 {
            out.push(rule(Token::Faint));
        }
        let (glyph, token) = if at == Some(i) {
            ("\u{25cf}", Token::Path)
        } else if c.recommended == Some(i) {
            marks::mark(Mark::Recommended, ctx.plain)
        } else {
            ("\u{25cb}", Token::Dim)
        };
        out.push(Span::styled(glyph, style_at(token, d)));
    }
    out
}

/// One row of a list in `grid.width` columns: the bar of the chosen row in column 0, the mark in
/// column 2, the text from column 4 and one blank column after the mark. With a control the
/// value column holds its stop (or `value` when no stop is chosen) and, from 56 text columns, the
/// toggle or slider stands left of it. A hint stands flush right. The tint of the chosen row
/// covers the whole width. A single name that does not fit is shortened in the middle, other
/// cells and values at their end. `control` holds the control and the stop shown (an unsaved move).
pub fn list_row(
    cells: &[Cell],
    control: Option<(&Control, Option<usize>)>,
    value: Value<'_>,
    mark: Option<Mark>,
    chosen: bool,
    grid: Grid,
) -> Shown {
    list_row_at(cells, control, value, mark, chosen, grid, Ctx::now())
}

/// [`list_row`] for a terminal.
pub fn list_row_at(
    cells: &[Cell],
    control: Option<(&Control, Option<usize>)>,
    value: Value<'_>,
    mark: Option<Mark>,
    chosen: bool,
    grid: Grid,
    ctx: Ctx,
) -> Shown {
    let d = ctx.depth;
    let tw = grid.tw();
    let text_col = u(space::ROW_TEXT);
    let mut canvas = Canvas::default();
    let mut shortened = false;
    if chosen {
        canvas.put(u(space::ROW_BAR), vec![Span::styled(BAR_GLYPH, style_at(Token::Path, d))]);
    }
    if let Some(m) = mark {
        canvas.put(u(space::ROW_MARK), vec![mark_span(m, ctx)]);
    }
    let changed = mark == Some(Mark::Changed);
    let has_value = control.is_some() || matches!(value, Value::Column(_));
    if has_value {
        let vw = grid.value_w();
        let vx = tw.saturating_sub(vw);
        let room = if grid.wide() && control.is_some() {
            vx.saturating_sub(u(space::TRACK_ROOM))
        } else {
            vx.saturating_sub(2)
        };
        let (label, cut) = label_spans(cells, room, d);
        shortened |= cut;
        canvas.put(text_col, label);
        let value_col = grid.value_col();
        let loud = chosen || changed;
        if let Some((c, at)) = control {
            let shown = at
                .and_then(|i| c.stops.get(i))
                .map(|s| s.label.clone())
                .or_else(|| match value {
                    Value::Column(t) => Some(t.to_owned()),
                    _ => None,
                })
                .unwrap_or_else(|| "custom".to_owned());
            let token = if at != c.current {
                Token::Path
            } else if loud {
                Token::Text
            } else {
                Token::Dim
            };
            let mut vs = style_at(token, d);
            if loud {
                vs = vs.add_modifier(Modifier::BOLD);
            }
            let track = track_spans(c, at, ctx);
            let value_spans = if grid.wide() {
                let end = grid.track_end();
                if let Some(start) = end.checked_sub(spans_width(&track)) {
                    if chosen && c.kind == ControlKind::Slider {
                        if let Some(left) = start.checked_sub(2) {
                            canvas.put(left, vec![Span::styled("\u{2039}", style_at(Token::Dim, d))]);
                        }
                        canvas.put(end + 1, vec![Span::styled("\u{203a}", style_at(Token::Dim, d))]);
                    }
                    canvas.put(start, track);
                }
                vec![Span::styled(shown, vs)]
            } else if c.kind == ControlKind::Toggle {
                let mut v = track;
                v.push(Span::raw(" "));
                v.push(Span::styled(shown, vs));
                v
            } else if chosen {
                vec![
                    Span::styled("\u{2039} ", style_at(Token::Dim, d)),
                    Span::styled(shown, vs),
                    Span::styled(" \u{203a}", style_at(Token::Dim, d)),
                ]
            } else {
                vec![Span::styled(shown, vs)]
            };
            let (v, cut) = cut_spans(value_spans, vw);
            shortened |= cut;
            canvas.put(value_col, v);
        } else if let Value::Column(t) = value {
            let token = if t != "unset" && loud { Token::Text } else { Token::Dim };
            let mut vs = style_at(token, d);
            if loud {
                vs = vs.add_modifier(Modifier::BOLD);
            }
            let cut = cut_end(t, vw);
            shortened |= cut.shortened;
            canvas.put(value_col, vec![Span::styled(cut.text, vs)]);
        }
    } else if let Value::Hint(h) = value
        && !h.is_empty()
    {
        let hint = cut_end(h, tw);
        let hint_w = w(&hint.text);
        let (label, cut) = label_spans(cells, tw.saturating_sub(hint_w + u(space::CELL)), d);
        shortened |= cut || hint.shortened;
        canvas.put(text_col, label);
        canvas.put(
            (text_col + tw).saturating_sub(hint_w),
            vec![Span::styled(hint.text, style_at(Token::Dim, d))],
        );
    } else {
        let (label, cut) = label_spans(cells, tw, d);
        shortened |= cut;
        canvas.put(text_col, label);
    }
    let tint = chosen.then(|| palette::selected_at(d));
    Shown {
        line: canvas.render(grid.width, tint),
        shortened,
    }
}

// ---- tabs, key row, more ----

fn digits(n: usize) -> usize {
    n.to_string().len()
}

/// The tab names three apart, the open one cyan and bold and the others dim (`at` is `None` when
/// no tab is open). When they do not fit the open one always shows, the first ones fall away and
/// `+N` counts the ones cut at the right.
pub fn tabs<S: AsRef<str>>(labels: &[S], at: Option<usize>, width: usize) -> Line<'static> {
    tabs_at(labels, at, width, Ctx::now())
}

/// [`tabs`] for a terminal.
pub fn tabs_at<S: AsRef<str>>(labels: &[S], at: Option<usize>, width: usize, ctx: Ctx) -> Line<'static> {
    let n = labels.len();
    if n == 0 {
        return Line::default();
    }
    let sep = u(space::CELL);
    let joined = |from: usize, to: usize| -> usize {
        labels[from..to].iter().map(|l| w(l.as_ref())).sum::<usize>() + sep * to.saturating_sub(from + 1)
    };
    let mut from = 0;
    if let Some(open) = at.map(|a| a.min(n - 1)) {
        while from < open && joined(from, open + 1) > width.saturating_sub(sep + 2) {
            from += 1;
        }
    }
    let suffix = |rest: usize| if rest > 0 { sep + 1 + digits(rest) } else { 0 };
    let mut count = n - from;
    while count > 1 && joined(from, from + count) + suffix(n - from - count) > width {
        count -= 1;
    }
    let mut spans = Vec::new();
    for (i, label) in labels.iter().enumerate().skip(from).take(count) {
        if i > from {
            spans.push(Span::raw(" ".repeat(sep)));
        }
        let look = if Some(i) == at {
            style_at(Token::Path, ctx.depth).add_modifier(Modifier::BOLD)
        } else {
            style_at(Token::Dim, ctx.depth)
        };
        spans.push(Span::styled(label.as_ref().to_owned(), look));
    }
    let rest = n - from - count;
    if rest > 0 && joined(from, from + count) + suffix(rest) <= width {
        spans.push(Span::styled(
            format!("{}+{rest}", " ".repeat(sep)),
            style_at(Token::Dim, ctx.depth),
        ));
    }
    Line::from(cut_spans(spans, width).0)
}

/// The key row: each key as its word and then the key dim (`change ←/→`), three columns apart.
/// When the row is too long keys fall away from the right, but a last `esc` stays. `keys` are
/// pairs of the word and the key.
pub fn keys_row(keys: &[(&str, &str)], width: usize) -> Line<'static> {
    keys_row_at(keys, width, Ctx::now())
}

/// [`keys_row`] for a terminal.
pub fn keys_row_at(keys: &[(&str, &str)], width: usize, ctx: Ctx) -> Line<'static> {
    let sep = u(space::CELL);
    let total = |k: &[(&str, &str)]| -> usize {
        k.iter().map(|(label, key)| w(label) + 1 + w(key)).sum::<usize>() + sep * k.len().saturating_sub(1)
    };
    let mut kept: Vec<(&str, &str)> = keys.to_vec();
    while kept.len() > 1 && total(&kept) > width {
        let last_is_esc = kept.last().is_some_and(|(_, key)| *key == "esc");
        let gone = if last_is_esc { kept.len() - 2 } else { kept.len() - 1 };
        kept.remove(gone);
    }
    let mut spans = Vec::new();
    for (i, (label, key)) in kept.iter().enumerate() {
        let lead = if i > 0 { " ".repeat(sep) } else { String::new() };
        spans.push(Span::raw(format!("{lead}{label} ")));
        spans.push(Span::styled((*key).to_owned(), style_at(Token::Dim, ctx.depth)));
    }
    Line::from(cut_spans(spans, width).0)
}

/// `+N more`, dim: the row that a list that goes on ends with.
pub fn more(n: usize) -> Line<'static> {
    more_at(n, Ctx::now())
}

/// [`more`] for a terminal.
pub fn more_at(n: usize, ctx: Ctx) -> Line<'static> {
    Line::from(Span::styled(format!("+{n} more"), style_at(Token::Dim, ctx.depth)))
}

// ---- reading box, reader ----

/// The reading box under a list: `text` in full on the raised ground, wrapped inside the
/// insets of a panel of `panel_w` columns, up to `size.read_box()` rows (3, tiny 1), each
/// `panel_w` columns wide. When the text needs more rows the last one ends in `ctrl+o read all`.
/// Empty text gives no rows.
pub fn reading_box(text: &str, panel_w: usize, size: Size) -> Vec<Line<'static>> {
    reading_box_at(text, panel_w, size, Ctx::now())
}

/// [`reading_box`] for a terminal.
pub fn reading_box_at(text: &str, panel_w: usize, size: Size, ctx: Ctx) -> Vec<Line<'static>> {
    if text.is_empty() {
        return Vec::new();
    }
    let d = ctx.depth;
    let tw = panel_w.saturating_sub(2 * u(space::IN));
    let wrap_w = if size.tiny() { tw } else { tw.saturating_sub(2) };
    let rows = wrap_at(text, wrap_w);
    let max = u(size.read_box()).max(1);
    let overflow = rows.len() > max;
    let tint = palette::surface_at(Token::Raised, d).map(|c| Style::default().bg(c));
    rows.into_iter()
        .take(max)
        .enumerate()
        .map(|(j, row)| {
            let left = vec![Span::raw(row)];
            let spans = if overflow && j + 1 == max {
                let right = vec![
                    Span::styled("ctrl+o", style_at(Token::Path, d)),
                    Span::styled(" read all", style_at(Token::Dim, d)),
                ];
                spread(left, right, tw)
            } else {
                left
            };
            let mut canvas = Canvas::default();
            canvas.put(u(space::IN), spans);
            canvas.render(panel_w, tint)
        })
        .collect()
}

/// The reader: the whole `text` wrapped inside the insets of a panel of `panel_w` columns, one
/// line per row, each `panel_w` columns wide (the caller scrolls).
pub fn reader(text: &str, panel_w: usize) -> Vec<Line<'static>> {
    let tw = panel_w.saturating_sub(2 * u(space::IN));
    wrap_at(text, tw)
        .into_iter()
        .map(|row| {
            let mut canvas = Canvas::default();
            canvas.put(u(space::IN), vec![Span::raw(row)]);
            canvas.render(panel_w, None)
        })
        .collect()
}

// ---- buttons ----

/// The buttons of a question in one row: each is ` Once y ` (one blank column each side, the
/// word and then the key) on the line ground, the chosen one bold on the tint; two columns
/// between buttons.
pub fn buttons(items: &[(char, String)], chosen: Option<usize>) -> Vec<Span<'static>> {
    buttons_at(items, chosen, Ctx::now())
}

/// [`buttons`] for a terminal.
pub fn buttons_at(items: &[(char, String)], chosen: Option<usize>, ctx: Ctx) -> Vec<Span<'static>> {
    let d = ctx.depth;
    let pad = " ".repeat(u(space::BUTTON_PAD));
    let mut out = Vec::new();
    for (i, (key, label)) in items.iter().enumerate() {
        if i > 0 {
            out.push(Span::raw(" ".repeat(u(space::BUTTON))));
        }
        let on = chosen == Some(i);
        let ground = if on {
            palette::selected_at(d)
        } else {
            with_bg(Style::default(), palette::surface_at(Token::Line, d))
        };
        let word = if on {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let key_style = style_at(if on { Token::Path } else { Token::Dim }, d);
        out.push(Span::styled(format!("{pad}{label}{pad}"), word.patch(ground)));
        out.push(Span::styled(format!("{key}{pad}"), key_style.patch(ground)));
    }
    out
}

// ---- the context bar ----

/// The colour token of the tone of a part: messages `Text`, tool results `Shell`, files and
/// instructions `Ok`, tools `Agent`, system prompt `Path`, memory `Warn`, vocabulary the number
/// colour, the free part `Line`.
pub fn tone_token(tone: StatsTone) -> Token {
    match tone {
        StatsTone::Plain => Token::Text,
        StatsTone::Dim => Token::Dim,
        StatsTone::Ok => Token::Ok,
        StatsTone::Warn => Token::Warn,
        StatsTone::Path => Token::Path,
        StatsTone::Err => Token::Err,
        StatsTone::Agent => Token::Agent,
        StatsTone::Shell => Token::Shell,
        StatsTone::Number => Token::SynNumber,
        StatsTone::Line => Token::Line,
    }
}

/// The cells of each part in a bar of `width` columns. They add up to `width` exactly (the
/// largest remainder gets the spare cells) and a part with tokens gets at least one cell when
/// the width allows it (else the largest parts get one each). The shares follow the permille of
/// the parts, or their tokens when no part has a permille; when all are 0 the last part fills it.
pub fn bar_cells(parts: &[BarPart], width: usize) -> Vec<usize> {
    let n = parts.len();
    let mut cells = vec![0usize; n];
    if n == 0 || width == 0 {
        return cells;
    }
    let mut weights: Vec<u128> = parts.iter().map(|p| u128::from(p.permille)).collect();
    if weights.iter().sum::<u128>() == 0 {
        weights = parts.iter().map(|p| u128::from(p.tokens)).collect();
    }
    let total: u128 = weights.iter().sum();
    if total == 0 {
        cells[n - 1] = width;
        return cells;
    }
    let need: Vec<bool> = parts.iter().map(|p| p.tokens > 0).collect();
    let must = need.iter().filter(|b| **b).count();
    if width < must {
        let mut order: Vec<usize> = (0..n).filter(|&i| need[i]).collect();
        order.sort_by_key(|&i| (Reverse(weights[i]), i));
        for &i in order.iter().take(width) {
            cells[i] = 1;
        }
        return cells;
    }
    let wide = width as u128;
    for (cell, weight) in cells.iter_mut().zip(&weights) {
        *cell = usize::try_from(wide * weight / total).unwrap_or(width);
    }
    for (cell, needed) in cells.iter_mut().zip(&need) {
        if *needed && *cell == 0 {
            *cell = 1;
        }
    }
    // how far a part is above (positive) or below (negative) its exact share, times the total
    let over = |cells: &[usize], i: usize| -> i128 { cells[i] as i128 * total as i128 - wide as i128 * weights[i] as i128 };
    let mut sum: usize = cells.iter().sum();
    while sum > width {
        let pick = (0..n)
            .filter(|&i| cells[i] > usize::from(need[i]))
            .max_by_key(|&i| (over(&cells, i), Reverse(i)));
        let Some(i) = pick else { break };
        cells[i] -= 1;
        sum -= 1;
    }
    while sum < width {
        let pick = (0..n)
            .filter(|&i| weights[i] > 0)
            .min_by_key(|&i| (over(&cells, i), i));
        let Some(i) = pick else { break };
        cells[i] += 1;
        sum += 1;
    }
    cells
}

/// A letter for each part, for a terminal without colour: the first letter of its name that no
/// earlier part took, else the first free capital.
pub fn letters(parts: &[BarPart]) -> Vec<char> {
    let mut used: Vec<char> = Vec::new();
    parts
        .iter()
        .map(|p| {
            let pick = p
                .label
                .chars()
                .filter(|c| c.is_alphanumeric())
                .map(|c| c.to_ascii_uppercase())
                .find(|c| !used.contains(c))
                .or_else(|| ('A'..='Z').find(|c| !used.contains(c)))
                .unwrap_or('#');
            used.push(pick);
            pick
        })
        .collect()
}

/// The context bar in `width` columns: one run of `█` per part in the colour of its tone, the
/// cells from [`bar_cells`]. Without colour each part is a run of its own letter. No parts give
/// a bar in the free colour.
pub fn bar(parts: &[BarPart], width: usize) -> Vec<Span<'static>> {
    bar_at(parts, width, Ctx::now())
}

/// [`bar`] for a terminal.
pub fn bar_at(parts: &[BarPart], width: usize, ctx: Ctx) -> Vec<Span<'static>> {
    if parts.is_empty() {
        return vec![Span::styled("\u{2588}".repeat(width), style_at(Token::Line, ctx.depth))];
    }
    let cells = bar_cells(parts, width);
    let letters = if ctx.depth == Depth::None { letters(parts) } else { Vec::new() };
    let mut out = Vec::new();
    for (i, (part, n)) in parts.iter().zip(&cells).enumerate() {
        if *n == 0 {
            continue;
        }
        let glyph = letters.get(i).copied().unwrap_or('\u{2588}');
        out.push(Span::styled(
            glyph.to_string().repeat(*n),
            style_at(tone_token(part.tone), ctx.depth),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use teff_core::protocol::ControlStop;

    const CTX: Ctx = Ctx {
        depth: Depth::TrueColor,
        plain: false,
    };
    const NONE: Ctx = Ctx {
        depth: Depth::None,
        plain: false,
    };

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn line_width(line: &Line<'_>) -> usize {
        spans_width(&line.spans)
    }

    /// One entry per column (every glyph used in these tests is one column wide).
    fn columns(line: &Line<'_>) -> Vec<(char, Style)> {
        let mut out = Vec::new();
        for span in &line.spans {
            for c in span.content.chars() {
                for k in 0..cw(c) {
                    out.push((if k == 0 { c } else { ' ' }, span.style));
                }
            }
        }
        out
    }

    fn chars_at(line: &Line<'_>, from: usize, len: usize) -> String {
        columns(line).iter().skip(from).take(len).map(|(c, _)| *c).collect()
    }

    fn fg(token: Token) -> Option<Color> {
        theme::color_at(token, Depth::TrueColor, true)
    }

    fn ground(token: Token) -> Option<Color> {
        palette::surface_at(token, Depth::TrueColor)
    }

    fn stop(value: &str, label: &str) -> ControlStop {
        ControlStop {
            value: value.to_owned(),
            label: label.to_owned(),
        }
    }

    fn toggle(on: bool) -> Control {
        Control {
            kind: ControlKind::Toggle,
            stops: vec![stop("true", "on"), stop("false", "off")],
            current: Some(usize::from(!on)),
            recommended: None,
            typed: false,
            key: "enter".to_owned(),
        }
    }

    fn slider(current: Option<usize>) -> Control {
        Control {
            kind: ControlKind::Slider,
            stops: vec![stop("1", "low"), stop("2", "mid"), stop("3", "high")],
            current,
            recommended: None,
            typed: false,
            key: "enter".to_owned(),
        }
    }

    fn part(label: &str, tokens: u64, permille: u16, tone: StatsTone) -> BarPart {
        BarPart {
            label: label.to_owned(),
            tokens,
            permille,
            tone,
        }
    }

    fn eight_parts() -> Vec<BarPart> {
        let tones = [
            StatsTone::Plain,
            StatsTone::Shell,
            StatsTone::Ok,
            StatsTone::Agent,
            StatsTone::Path,
            StatsTone::Warn,
            StatsTone::Number,
            StatsTone::Line,
        ];
        let permille = [400u16, 250, 150, 90, 60, 30, 15, 5];
        permille
            .iter()
            .zip(tones)
            .enumerate()
            .map(|(i, (p, tone))| part(&format!("Part {i}"), u64::from(*p) * 100, *p, tone))
            .collect()
    }

    // ---- wrapping and shortening ----

    #[test]
    fn wrap_breaks_at_spaces_and_keeps_every_word() {
        assert_eq!(wrap_at("foo bar", 3), ["foo", "bar"]);
        assert_eq!(wrap_at("alpha beta gamma", 11), ["alpha beta", "gamma"]);
        assert_eq!(wrap_at("a\n\nb", 10), ["a", "", "b"]);
        let long = "word ".repeat(60);
        for width in [7, 20, 56, 104] {
            let rows = wrap_at(&long, width);
            assert!(rows.iter().all(|r| w(r) <= width), "width {width}");
            assert_eq!(rows.join(" ").split_whitespace().count(), 60);
        }
    }

    #[test]
    fn wrap_handles_empty_input_and_a_width_of_zero() {
        assert_eq!(wrap_at("", 10), [""]);
        assert_eq!(wrap_at("", 0), [""]);
        assert_eq!(wrap_at("ab", 0), ["a", "b"]);
        assert_eq!(wrap_at("   ", 10), ["   "]);
        assert_eq!(wrap_at("a\r\nb", 10), ["a", "b"]);
    }

    #[test]
    fn wrap_breaks_a_long_unix_path_after_its_separators() {
        let path = format!("/home/user/projects/{}/src/{}/mod.rs", "a-long-directory-name".repeat(3), "nested_folder_name".repeat(3));
        assert!(!path.contains(' '));
        for width in [20, 40, 60, 100] {
            let rows = wrap_at(&path, width);
            assert_eq!(rows.concat(), path, "nothing is lost at {width}");
            assert!(rows.iter().all(|r| w(r) <= width), "width {width}");
            let (last, rest) = rows.split_last().expect("rows");
            assert!(!last.is_empty());
            for row in rest {
                let end = row.chars().last().expect("a character");
                assert!(matches!(end, '/' | '-' | '_'), "row {row:?} at {width} ends in a separator");
            }
        }
    }

    #[test]
    fn wrap_breaks_a_long_windows_path_after_its_separators() {
        let path = format!("C:\\Users\\someone\\Documents\\{}\\build\\{}.txt", "very-long-folder".repeat(4), "report_final".repeat(4));
        for width in [24, 60] {
            let rows = wrap_at(&path, width);
            assert_eq!(rows.concat(), path);
            assert!(rows.iter().all(|r| w(r) <= width));
            for row in &rows[..rows.len() - 1] {
                let end = row.chars().last().expect("a character");
                assert!(matches!(end, '\\' | '-' | '_'), "row {row:?} ends in a separator");
            }
        }
    }

    #[test]
    fn wrap_a_path_of_140_characters_without_any_break_sign() {
        let path = "x".repeat(140);
        let rows = wrap_at(&path, 60);
        assert_eq!(rows, ["x".repeat(60), "x".repeat(60), "x".repeat(20)]);
        let spaced = format!("{} {}", "y".repeat(139), "z");
        let rows = wrap_at(&spaced, 60);
        assert_eq!(rows.concat().replace(' ', ""), format!("{}z", "y".repeat(139)));
        assert!(rows.iter().all(|r| w(r) <= 60));
    }

    #[test]
    fn wrap_never_splits_a_wide_character_and_counts_columns() {
        let text = "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}";
        let rows = wrap_at(text, 5);
        assert_eq!(rows.concat(), text);
        assert!(rows.iter().all(|r| w(r) <= 5));
        assert_eq!(rows[0], "\u{65e5}\u{672c}");
        let rows = wrap_at(text, 1);
        assert_eq!(rows.len(), 8, "a wide character alone in a row of one column");
        assert_eq!(rows.concat(), text);
    }

    #[test]
    fn wrap_keeps_a_zero_width_character_with_the_one_before() {
        let rows = wrap_at("a\u{200b}b", 1);
        assert_eq!(rows.concat(), "a\u{200b}b");
        assert!(rows.iter().all(|r| w(r) <= 1));
        let rows = wrap_at("e\u{301}e\u{301}e\u{301}", 2);
        assert_eq!(rows.concat(), "e\u{301}e\u{301}e\u{301}");
        assert!(rows.iter().all(|r| w(r) <= 2));
    }

    #[test]
    fn cuts_end_with_the_ellipsis_and_say_so() {
        let kept = cut_end("short", 10);
        assert_eq!((kept.text.as_str(), kept.shortened), ("short", false));
        let cut = cut_end("0123456789", 6);
        assert_eq!((cut.text.as_str(), cut.shortened), ("01234\u{2026}", true));
        assert_eq!(w(&cut.text), 6);
        let nothing = cut_end("abc", 0);
        assert_eq!((nothing.text.as_str(), nothing.shortened), ("", true));
        let empty = cut_end("", 0);
        assert!(!empty.shortened);
        let wide = cut_end("\u{65e5}\u{672c}\u{8a9e}", 5);
        assert_eq!(wide.text, "\u{65e5}\u{672c}\u{2026}");
        assert!(wide.shortened && w(&wide.text) <= 5);
        let start = cut_start("0123456789", 6);
        assert_eq!((start.text.as_str(), start.shortened), ("\u{2026}56789", true));
        assert!(!cut_start("abc", 3).shortened);
    }

    #[test]
    fn cut_middle_keeps_the_first_third_and_the_last_two_thirds() {
        let cut = cut_middle("0123456789abcdefghijklmnopqrstuvwxyz", 13);
        assert_eq!(cut.text, "0123\u{2026}stuvwxyz");
        assert!(cut.shortened);
        assert_eq!(w(&cut.text), 13);
        assert_eq!(cut_middle("0123456789", 7).text, "012345\u{2026}");
        assert!(!cut_middle("fits", 4).shortened);
        let names = [
            format!("tokenrouter/deepseek/{}-a", "x".repeat(40)),
            format!("tokenrouter/deepseek/{}-b", "x".repeat(40)),
            format!("tokenrouter/deepseek/{}-c", "x".repeat(40)),
        ];
        let cut: Vec<String> = names.iter().map(|n| cut_middle(n, 40).text).collect();
        assert!(cut.iter().all(|c| w(c) <= 40 && c.contains(ELLIPSIS)));
        assert_ne!(cut[0], cut[1]);
        assert_ne!(cut[1], cut[2]);
        assert!(cut[2].ends_with("-c"));
    }

    #[test]
    fn cut_spans_keep_the_style_of_the_span_they_cut() {
        let red = style_at(Token::Err, CTX.depth);
        let blue = style_at(Token::Path, CTX.depth);
        let spans = vec![Span::styled("abcd", red), Span::styled("efgh", blue)];
        let (kept, cut) = cut_spans(spans.clone(), 8);
        assert!(!cut);
        assert_eq!(kept, spans);
        let (out, cut) = cut_spans(spans.clone(), 6);
        assert!(cut);
        assert_eq!(spans_width(&out), 6);
        assert_eq!(out.last().expect("a span").content, "e\u{2026}");
        assert_eq!(out.last().expect("a span").style, blue);
        assert_eq!(cut_spans(spans, 0), (Vec::new(), true));
    }

    #[test]
    fn spread_puts_the_right_part_flush_right() {
        let row = spread(vec![Span::raw("left")], vec![Span::raw("right")], 20);
        assert_eq!(spans_width(&row), 20);
        assert_eq!(row.iter().map(|s| s.content.as_ref()).collect::<String>(), format!("left{}right", " ".repeat(11)));
        let tight = spread(vec![Span::raw("abcdefghij")], vec![Span::raw("right")], 12);
        assert_eq!(spans_width(&tight), 12);
        assert!(tight.iter().map(|s| s.content.as_ref()).collect::<String>().ends_with("right"));
        let none = spread(vec![Span::raw("abc")], vec![Span::raw("right")], 5);
        assert!(spans_width(&none) <= 5);
    }

    // ---- block ----

    #[test]
    fn text_widths_use_the_text_column_and_the_gap() {
        assert_eq!(text_width(80), 80 - 3 - 3);
        assert_eq!(prose_width(80), 74);
        assert_eq!(prose_width(240), 104);
        assert_eq!(text_width(4), 0);
    }

    #[test]
    fn a_bar_stands_on_every_row_of_a_block() {
        for n in [1usize, 2, 9] {
            let rows: Vec<Vec<Span<'static>>> = (0..n).map(|i| vec![Span::raw(format!("row {i}"))]).collect();
            let lines = block_at(rows, Token::Path, Token::Raised, 40, CTX);
            assert_eq!(lines.len(), n + 2, "one padding row above and below");
            for (i, line) in lines.iter().enumerate() {
                let first = &line.spans[0];
                assert_eq!(first.content, BAR_GLYPH, "row {i}");
                assert_eq!(first.style.fg, fg(Token::Path), "row {i}");
                assert_eq!(first.style.bg, ground(Token::Raised), "the bar stands on the ground, row {i}");
            }
            assert_eq!(text(&lines[1]).trim_end(), format!("{BAR_GLYPH}  row 0"));
            assert_eq!(chars_at(&lines[1], 3, 5), "row 0", "the text starts in the text column");
        }
    }

    #[test]
    fn the_ground_of_a_block_ends_in_one_straight_column() {
        for width in [20, 40, 80, 120, 240] {
            let rows = vec![vec![Span::raw("a")], vec![Span::raw("a longer row of text")], vec![]];
            let lines = block_at(rows, Token::Agent, Token::Raised, width, CTX);
            for line in &lines {
                assert_eq!(line_width(line), width);
                let last = columns(line).pop().expect("a column");
                assert_eq!(last.1.bg, ground(Token::Raised), "the ground reaches the last column");
                assert!(line.spans.iter().all(|s| s.style.bg == ground(Token::Raised)));
            }
        }
    }

    #[test]
    fn a_row_wider_than_the_block_is_shortened_with_the_sign() {
        let lines = bar_rows_at(vec![vec![Span::raw("x".repeat(100))]], Token::Path, Token::Raised, 30, CTX);
        assert_eq!(line_width(&lines[0]), 30);
        assert!(text(&lines[0]).contains(ELLIPSIS));
    }

    #[test]
    fn bar_rows_add_no_padding_rows() {
        let lines = bar_rows_at(vec![vec![Span::raw("a")], vec![Span::raw("b")]], Token::Faint, Token::Raised, 30, CTX);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[0].style.fg, fg(Token::Faint));
    }

    #[test]
    fn without_colour_a_block_has_bars_but_no_ground_and_no_padding() {
        let lines = block_at(vec![vec![Span::raw("hello")]], Token::Path, Token::Raised, 30, NONE);
        assert_eq!(lines.len(), 1);
        assert_eq!(text(&lines[0]), format!("{BAR_GLYPH}  hello"));
        assert!(lines[0].spans.iter().all(|s| s.style.bg.is_none()));
    }

    #[test]
    fn the_gutter_puts_one_blank_column_after_the_mark() {
        for m in marks::ALL {
            if m == Mark::Moving {
                continue;
            }
            let g = gutter_at(Some(m), CTX);
            assert_eq!(spans_width(&g), 3, "{m:?}");
            let t: String = g.iter().map(|s| s.content.as_ref()).collect();
            assert!(t.starts_with(' ') && t.ends_with(' '), "{m:?}");
        }
        let moving = gutter_at(Some(Mark::Moving), CTX);
        assert_eq!(spans_width(&moving), 3);
        assert_eq!(moving[1].content, " ");
        let none = gutter_at(None, CTX);
        assert_eq!(none.iter().map(|s| s.content.as_ref()).collect::<String>(), "   ");
        let plain = gutter_at(Some(Mark::Failed), Ctx { depth: Depth::TrueColor, plain: true });
        assert_eq!(plain[1].content, "\u{d7}");
    }

    // ---- list_row ----

    #[test]
    fn list_row_columns_at_four_panel_widths() {
        for width in [56usize, 64, 76, 88] {
            let grid = Grid::new(width).with_longest(8);
            for chosen in [false, true] {
                for m in marks::ALL {
                    if m == Mark::Moving {
                        continue;
                    }
                    let row = list_row_at(&[Cell::plain("Name")], None, Value::Empty, Some(m), chosen, grid, CTX).line;
                    let cols = columns(&row);
                    assert_eq!(cols.len(), width, "{m:?} at {width}");
                    assert_eq!(cols[0].0, if chosen { '\u{2503}' } else { ' ' });
                    assert_eq!(cols[1].0, ' ');
                    assert_eq!(cols[2].0.to_string(), marks::mark(m, false).0, "the mark stands in column 2");
                    assert_eq!(cols[3].0, ' ', "one blank column after the mark, {m:?}");
                    assert_eq!(cols[4].0, 'N', "the text stands in column 4");
                }
            }
        }
    }

    #[test]
    fn list_row_marks_have_plain_twins() {
        let grid = Grid::new(64);
        let plain = Ctx { depth: Depth::TrueColor, plain: true };
        let row = list_row_at(&[Cell::plain("Name")], None, Value::Empty, Some(Mark::Chosen), false, grid, plain).line;
        assert_eq!(chars_at(&row, 2, 3), "\u{221a} N");
    }

    #[test]
    fn the_tint_of_the_chosen_row_covers_the_whole_width() {
        for width in [56usize, 64, 88] {
            let grid = Grid::new(width);
            let row = list_row_at(&[Cell::plain("Name")], None, Value::Hint("hint"), None, true, grid, CTX).line;
            let cols = columns(&row);
            assert_eq!(cols.len(), width);
            assert!(cols.iter().all(|(_, s)| s.bg == ground(Token::Select)), "the tint runs from column 0 to the last");
            assert_eq!(cols[0].1.fg, fg(Token::Path));
            let plain = list_row_at(&[Cell::plain("Name")], None, Value::Empty, None, false, grid, CTX).line;
            assert!(columns(&plain).iter().all(|(_, s)| s.bg.is_none()));
        }
    }

    #[test]
    fn the_value_column_and_the_toggle_end_at_each_width() {
        // (width, value column, where the toggle ends)
        for (width, value_col, track_end) in [(56usize, 30usize, 26usize), (64, 42, 38), (76, 54, 50), (88, 66, 62)] {
            let grid = Grid::new(width).with_longest(8);
            assert_eq!(grid.value_col(), value_col, "{width}");
            assert_eq!(grid.track_end(), track_end, "{width}");
            let on = toggle(true);
            let off = toggle(false);
            let row_on = list_row_at(&[Cell::plain("Label")], Some((&on, Some(0))), Value::Empty, None, false, grid, CTX).line;
            let row_off = list_row_at(&[Cell::plain("Label")], Some((&off, Some(1))), Value::Empty, None, false, grid, CTX).line;
            assert_eq!(line_width(&row_on), width);
            assert_eq!(line_width(&row_off), width);
            if grid.wide() {
                assert_eq!(chars_at(&row_on, track_end - 3, 3), "\u{2501}\u{2501}\u{25cf}");
                assert_eq!(chars_at(&row_off, track_end - 3, 3), "\u{25cf}\u{2501}\u{2501}");
                assert_eq!(chars_at(&row_on, track_end, 4), "    ", "four columns between the toggle and the value");
                assert_eq!(chars_at(&row_on, value_col, 2), "on");
                assert_eq!(chars_at(&row_off, value_col, 3), "off");
            } else {
                assert_eq!(chars_at(&row_on, value_col, 6), "\u{2501}\u{2501}\u{25cf} on");
                assert_eq!(chars_at(&row_off, value_col, 7), "\u{25cf}\u{2501}\u{2501} off");
            }
        }
    }

    #[test]
    fn a_toggle_shows_on_every_row_not_only_the_chosen_one() {
        let grid = Grid::new(88);
        let c = toggle(true);
        for chosen in [false, true] {
            let row = list_row_at(&[Cell::plain("Plan before changing")], Some((&c, Some(0))), Value::Empty, None, chosen, grid, CTX);
            assert!(!row.shortened);
            assert!(text(&row.line).contains("Plan before changing"), "the label is whole");
            assert_eq!(chars_at(&row.line, 59, 3), "\u{2501}\u{2501}\u{25cf}");
        }
        let on = list_row_at(&[Cell::plain("a")], Some((&c, Some(0))), Value::Empty, None, false, grid, CTX).line;
        assert_eq!(columns(&on)[60].1.fg, fg(Token::Ok), "a boolean toggle that is on is green");
        let off = toggle(false);
        let off_row = list_row_at(&[Cell::plain("a")], Some((&off, Some(1))), Value::Empty, None, false, grid, CTX).line;
        assert_eq!(columns(&off_row)[59].1.fg, fg(Token::Dim));
    }

    #[test]
    fn a_slider_has_arrows_only_on_the_chosen_row() {
        let grid = Grid::new(88);
        let c = slider(Some(1));
        let chosen = list_row_at(&[Cell::plain("Reviews")], Some((&c, Some(1))), Value::Empty, None, true, grid, CTX).line;
        let other = list_row_at(&[Cell::plain("Reviews")], Some((&c, Some(1))), Value::Empty, None, false, grid, CTX).line;
        let end = grid.track_end();
        let track = "\u{25cb}\u{2501}\u{2501}\u{25cf}\u{2501}\u{2501}\u{25cb}";
        assert_eq!(chars_at(&other, end - 7, 7), track);
        assert_eq!(chars_at(&chosen, end - 7, 7), track);
        assert_eq!(chars_at(&chosen, end - 9, 1), "\u{2039}");
        assert_eq!(chars_at(&chosen, end + 1, 1), "\u{203a}");
        assert_eq!(chars_at(&other, end - 9, 1), " ");
        assert_eq!(chars_at(&other, end + 1, 1), " ");
        assert_eq!(chars_at(&chosen, grid.value_col(), 3), "mid");
        assert_eq!(columns(&chosen)[end - 4].1.fg, fg(Token::Path), "the knob is cyan");
    }

    #[test]
    fn a_narrow_slider_becomes_a_value_between_arrows() {
        let grid = Grid::new(56).with_longest(8);
        let c = slider(Some(1));
        let chosen = list_row_at(&[Cell::plain("Reviews")], Some((&c, Some(1))), Value::Empty, None, true, grid, CTX).line;
        let other = list_row_at(&[Cell::plain("Reviews")], Some((&c, Some(1))), Value::Empty, None, false, grid, CTX).line;
        assert_eq!(chars_at(&chosen, grid.value_col(), 7), "\u{2039} mid \u{203a}");
        assert_eq!(chars_at(&other, grid.value_col(), 3), "mid");
        assert_eq!(line_width(&chosen), 56);
    }

    #[test]
    fn a_custom_value_shows_as_it_is_with_no_stop_chosen() {
        let grid = Grid::new(88);
        let c = slider(None);
        let row = list_row_at(&[Cell::plain("Compact at")], Some((&c, None)), Value::Column("65%"), None, false, grid, CTX).line;
        assert_eq!(chars_at(&row, grid.value_col(), 3), "65%");
        assert!(!text(&row).contains('\u{25cf}'), "no knob on a stop");
        assert_eq!(columns(&row)[grid.value_col()].1.fg, fg(Token::Dim));
        let bare = list_row_at(&[Cell::plain("Compact at")], Some((&c, None)), Value::Empty, None, false, grid, CTX).line;
        assert_eq!(chars_at(&bare, grid.value_col(), 6), "custom");
    }

    #[test]
    fn a_changed_row_has_its_dot_and_a_bold_value() {
        let grid = Grid::new(88);
        let c = slider(Some(2));
        let row = list_row_at(&[Cell::plain("Reviews")], Some((&c, Some(2))), Value::Empty, Some(Mark::Changed), false, grid, CTX).line;
        let cols = columns(&row);
        assert_eq!((cols[2].0, cols[2].1.fg), ('\u{25aa}', fg(Token::Warn)));
        let at = grid.value_col();
        assert!(cols[at].1.add_modifier.contains(Modifier::BOLD));
        assert_eq!(cols[at].1.fg, fg(Token::Text));
        let calm = list_row_at(&[Cell::plain("Reviews")], Some((&c, Some(2))), Value::Empty, None, false, grid, CTX).line;
        assert!(!columns(&calm)[at].1.add_modifier.contains(Modifier::BOLD));
        assert_eq!(columns(&calm)[at].1.fg, fg(Token::Dim));
    }

    #[test]
    fn a_plain_value_stands_in_the_value_column_and_is_cut_at_its_end() {
        let grid = Grid::new(88);
        let row = list_row_at(&[Cell::plain("Test command")], None, Value::Column("cargo test"), None, false, grid, CTX);
        assert_eq!(chars_at(&row.line, grid.value_col(), 10), "cargo test");
        assert!(!row.shortened);
        let long = "cargo test --workspace --no-fail-fast --features integration";
        let cut = list_row_at(&[Cell::plain("Test command")], None, Value::Column(long), None, false, grid, CTX);
        assert!(cut.shortened);
        assert_eq!(line_width(&cut.line), 88);
        let value = chars_at(&cut.line, grid.value_col(), 18);
        assert!(value.ends_with(ELLIPSIS) && value.starts_with("cargo test"));
    }

    #[test]
    fn a_hint_stands_flush_right_inside_the_inset() {
        for width in [56usize, 64, 88] {
            let grid = Grid::new(width);
            let row = list_row_at(&[Cell::plain("Name")], None, Value::Hint("200k  $$"), None, false, grid, CTX);
            assert!(!row.shortened);
            assert_eq!(line_width(&row.line), width);
            assert_eq!(chars_at(&row.line, width - 4 - 8, 8), "200k  $$");
            assert_eq!(chars_at(&row.line, width - 4, 4), "    ");
        }
    }

    #[test]
    fn cells_stand_in_columns_three_apart() {
        let grid = Grid::new(88);
        let first = first_col(12, grid.tw());
        let a = list_row_at(&[Cell::plain("/new").padded(first), Cell::dim("Start a fresh session")], None, Value::Empty, None, false, grid, CTX).line;
        let b = list_row_at(&[Cell::plain("/permissions").padded(first), Cell::dim("What teff may do")], None, Value::Empty, None, false, grid, CTX).line;
        assert_eq!(first, 12);
        assert_eq!(chars_at(&a, 4 + first + 3, 5), "Start");
        assert_eq!(chars_at(&b, 4 + first + 3, 4), "What");
        assert_eq!(chars_at(&a, 4 + first, 3), "   ");
        assert_eq!(first_col(100, 50), 30);
    }

    #[test]
    fn a_long_name_is_shortened_in_the_middle_and_the_row_says_so() {
        let name = format!("{}-the-end", "n".repeat(120));
        for width in [56usize, 64, 88] {
            let grid = Grid::new(width);
            let row = list_row_at(&[Cell::plain(name.clone())], None, Value::Hint("128k"), None, false, grid, CTX);
            assert!(row.shortened, "{width}");
            assert_eq!(line_width(&row.line), width);
            let t = text(&row.line);
            assert!(t.contains(ELLIPSIS) && t.contains("-the-end"), "{width}");
            let fit = list_row_at(&[Cell::plain("short")], None, Value::Hint("128k"), None, false, grid, CTX);
            assert!(!fit.shortened);
        }
    }

    #[test]
    fn a_row_in_a_tiny_panel_keeps_its_width() {
        for width in [0usize, 1, 5, 8, 12, 20] {
            let c = slider(Some(0));
            let row = list_row_at(&[Cell::plain("A very long name indeed")], Some((&c, Some(0))), Value::Hint("hint"), Some(Mark::Chosen), true, Grid::new(width), CTX);
            assert!(line_width(&row.line) <= width, "{width}");
        }
    }

    // ---- tabs, keys, more ----

    #[test]
    fn tabs_stand_three_apart_with_the_open_one_cyan_and_bold() {
        let labels = ["Essentials", "Models", "Work"];
        let line = tabs_at(&labels, Some(1), 80, CTX);
        assert_eq!(text(&line), "Essentials   Models   Work");
        let open = line.spans.iter().find(|s| s.content == "Models").expect("the open tab");
        assert_eq!(open.style.fg, fg(Token::Path));
        assert!(open.style.add_modifier.contains(Modifier::BOLD));
        let other = line.spans.iter().find(|s| s.content == "Work").expect("a tab");
        assert_eq!(other.style.fg, fg(Token::Dim));
        assert!(!other.style.add_modifier.contains(Modifier::BOLD));
        let none = tabs_at(&labels, None, 80, CTX);
        assert!(none.spans.iter().all(|s| s.style.fg == fg(Token::Dim) || s.style.fg.is_none()));
        assert_eq!(tabs_at::<&str>(&[], Some(0), 10, CTX).spans.len(), 0);
    }

    #[test]
    fn tabs_that_do_not_fit_keep_the_open_one_and_count_the_rest() {
        let labels = ["Essentials", "Models", "Work", "Git", "Context", "Screen", "Changed"];
        let line = tabs_at(&labels, Some(2), 24, CTX);
        assert_eq!(text(&line), "Models   Work   Git   +3");
        assert_eq!(line_width(&line), 24);
        let last = tabs_at(&labels, Some(6), 20, CTX);
        assert_eq!(text(&last), "Changed");
        let first = tabs_at(&labels, Some(0), 30, CTX);
        assert!(text(&first).starts_with("Essentials"));
        assert!(text(&first).contains('+'));
        for width in [10usize, 15, 20, 40, 60] {
            for (open, label) in labels.iter().enumerate() {
                let t = text(&tabs_at(&labels, Some(open), width, CTX));
                assert!(t.contains(label), "the open tab shows at {width}");
            }
        }
    }

    #[test]
    fn keys_row_is_the_word_then_the_key() {
        let keys = [("change", "\u{2190}/\u{2192}"), ("save", "enter"), ("close", "esc")];
        let line = keys_row_at(&keys, 60, CTX);
        assert_eq!(text(&line), "change \u{2190}/\u{2192}   save enter   close esc");
        let key = line.spans.iter().find(|s| s.content == "enter").expect("a key");
        assert_eq!(key.style.fg, fg(Token::Dim));
        let word = line.spans.iter().find(|s| s.content.contains("save")).expect("a word");
        assert!(word.style.fg.is_none());
    }

    #[test]
    fn keys_fall_away_from_the_right_and_esc_stays() {
        let keys = [("change", "\u{2190}/\u{2192}"), ("save", "enter"), ("close", "esc")];
        assert_eq!(text(&keys_row_at(&keys, 30, CTX)), "change \u{2190}/\u{2192}   close esc");
        assert_eq!(text(&keys_row_at(&keys, 15, CTX)), "close esc");
        let no_esc = [("a", "x"), ("b", "y"), ("c", "z")];
        assert_eq!(text(&keys_row_at(&no_esc, 9, CTX)), "a x   b y");
        for width in 0..40 {
            assert!(line_width(&keys_row_at(&keys, width, CTX)) <= width, "{width}");
        }
    }

    #[test]
    fn more_says_how_many_in_dim() {
        let line = more_at(3, CTX);
        assert_eq!(text(&line), "+3 more");
        assert_eq!(line.spans[0].style.fg, fg(Token::Dim));
    }

    // ---- reading box and reader ----

    #[test]
    fn the_reading_box_shows_a_short_text_whole_on_the_raised_ground() {
        let rows = reading_box_at("cargo test --workspace", 76, Size::of(80, 24), CTX);
        assert_eq!(rows.len(), 1);
        assert_eq!(line_width(&rows[0]), 76);
        assert_eq!(chars_at(&rows[0], 4, 22), "cargo test --workspace");
        assert!(rows[0].spans.iter().all(|s| s.style.bg == ground(Token::Raised)));
        assert!(!text(&rows[0]).contains("ctrl+o"));
        assert!(reading_box_at("", 76, Size::of(80, 24), CTX).is_empty());
    }

    #[test]
    fn the_reading_box_stops_at_three_rows_and_offers_the_reader() {
        let long = "word ".repeat(60);
        let rows = reading_box_at(&long, 76, Size::of(80, 24), CTX);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| line_width(r) == 76));
        assert!(text(&rows[2]).trim_end().ends_with("ctrl+o read all"));
        assert!(!text(&rows[0]).contains("ctrl+o"));
        let tiny = reading_box_at(&long, 56, Size::of(60, 15), CTX);
        assert_eq!(tiny.len(), 1);
        assert!(text(&tiny[0]).trim_end().ends_with("ctrl+o read all"));
        assert_eq!(line_width(&tiny[0]), 56);
        let fits = reading_box_at(&"word ".repeat(30), 76, Size::of(80, 24), CTX);
        assert_eq!(fits.len(), 3);
        assert!(!text(&fits[2]).contains("ctrl+o"));
    }

    #[test]
    fn the_reader_holds_the_whole_text() {
        let long = "word ".repeat(300);
        let rows = reader(&long, 88);
        assert!(rows.len() > 10);
        assert!(rows.iter().all(|r| line_width(r) == 88));
        let words: usize = rows.iter().map(|r| text(r).split_whitespace().count()).sum();
        assert_eq!(words, 300);
        assert_eq!(chars_at(&rows[0], 0, 4), "    ");
        assert_eq!(chars_at(&rows[0], 4, 4), "word");
        assert_eq!(reader("", 40).len(), 1);
    }

    // ---- buttons ----

    #[test]
    fn buttons_are_two_apart_with_a_space_each_side() {
        let items = [('y', "Once".to_owned()), ('a', "Always".to_owned()), ('n', "No".to_owned())];
        let row = buttons_at(&items, Some(1), CTX);
        let t: String = row.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(t, " Once y    Always a    No n ");
        assert_eq!(spans_width(&row), 8 + 2 + 10 + 2 + 6);
        let first = &row[0];
        assert_eq!(first.style.bg, ground(Token::Line));
        let chosen = &row[3];
        assert_eq!(chosen.content, " Always ");
        assert_eq!(chosen.style.bg, ground(Token::Select));
        assert!(chosen.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(row[4].style.fg, fg(Token::Path));
        assert_eq!(row[1].style.fg, fg(Token::Dim));
        let gap = &row[2];
        assert_eq!(gap.content, "  ");
        assert!(gap.style.bg.is_none());
        let none = buttons_at(&items, None, CTX);
        assert!(none.iter().all(|s| s.style.bg != ground(Token::Select)));
        assert!(buttons_at(&[], None, CTX).is_empty());
    }

    // ---- the context bar ----

    #[test]
    fn bar_cells_add_up_for_eight_parts_at_three_widths() {
        let parts = eight_parts();
        for width in [10usize, 40, 104] {
            let cells = bar_cells(&parts, width);
            assert_eq!(cells.len(), 8);
            assert_eq!(cells.iter().sum::<usize>(), width, "width {width}");
            assert!(cells.iter().all(|c| *c >= 1), "every part has a cell at {width}: {cells:?}");
            let spans = bar_at(&parts, width, CTX);
            assert_eq!(spans_width(&spans), width);
        }
        assert_eq!(bar_cells(&parts, 104)[0], 42);
        assert_eq!(bar_cells(&parts, 40)[0], 16);
    }

    #[test]
    fn bar_cells_add_up_over_many_splits() {
        let mut seed = 7u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u16
        };
        for _ in 0..100 {
            let count = usize::from(next() % 9) + 1;
            let mut shares: Vec<u16> = (0..count).map(|_| next() % 700).collect();
            let sum: u16 = shares.iter().sum::<u16>().max(1);
            for s in &mut shares {
                *s = (u32::from(*s) * 1000 / u32::from(sum)) as u16;
            }
            let parts: Vec<BarPart> = shares
                .iter()
                .enumerate()
                .map(|(i, s)| part(&format!("p{i}"), u64::from(*s), *s, StatsTone::Plain))
                .collect();
            for width in [1usize, 3, 8, 10, 33, 40, 77, 104] {
                let cells = bar_cells(&parts, width);
                assert_eq!(cells.iter().sum::<usize>(), width, "{shares:?} at {width}");
                let used = parts.iter().filter(|p| p.tokens > 0).count();
                if width >= used {
                    for (c, p) in cells.iter().zip(&parts) {
                        assert!(p.tokens == 0 || *c >= 1, "{shares:?} at {width}: {cells:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_part_with_tokens_keeps_a_cell_and_the_others_are_not_starved() {
        let parts = [
            part("Messages", 90_000, 900, StatsTone::Plain),
            part("Memory", 40, 1, StatsTone::Warn),
            part("Free", 99_960, 99, StatsTone::Line),
        ];
        let cells = bar_cells(&parts, 20);
        assert_eq!(cells.iter().sum::<usize>(), 20);
        assert!(cells[1] >= 1, "{cells:?}");
        assert_eq!(cells, [18, 1, 1]);
    }

    #[test]
    fn bar_without_a_part_with_tokens_and_without_any_part() {
        let zero = [part("a", 0, 0, StatsTone::Plain), part("b", 0, 0, StatsTone::Line)];
        assert_eq!(bar_cells(&zero, 10), [0, 10]);
        assert_eq!(bar_cells(&[], 10), Vec::<usize>::new());
        assert_eq!(bar_cells(&zero, 0), [0, 0]);
        let empty = bar_at(&[], 12, CTX);
        assert_eq!(spans_width(&empty), 12);
        assert_eq!(empty[0].style.fg, fg(Token::Line));
        let by_tokens = [part("a", 300, 0, StatsTone::Plain), part("b", 100, 0, StatsTone::Ok)];
        assert_eq!(bar_cells(&by_tokens, 40), [30, 10]);
    }

    #[test]
    fn a_bar_narrower_than_its_parts_gives_cells_to_the_largest() {
        let parts = eight_parts();
        let cells = bar_cells(&parts, 3);
        assert_eq!(cells, [1, 1, 1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn bar_colours_follow_the_tones() {
        let tones = [
            (StatsTone::Plain, Token::Text),
            (StatsTone::Shell, Token::Shell),
            (StatsTone::Ok, Token::Ok),
            (StatsTone::Agent, Token::Agent),
            (StatsTone::Path, Token::Path),
            (StatsTone::Warn, Token::Warn),
            (StatsTone::Number, Token::SynNumber),
            (StatsTone::Line, Token::Line),
            (StatsTone::Dim, Token::Dim),
            (StatsTone::Err, Token::Err),
        ];
        for (tone, token) in tones {
            assert_eq!(tone_token(tone), token);
        }
        let spans = bar_at(&eight_parts(), 40, CTX);
        assert_eq!(spans.len(), 8);
        assert_eq!(spans[1].style.fg, fg(Token::Shell));
        assert_eq!(spans[6].style.fg, fg(Token::SynNumber));
        assert_eq!(spans[7].style.fg, fg(Token::Line));
        assert!(spans.iter().all(|s| s.content.chars().all(|c| c == '\u{2588}')));
    }

    #[test]
    fn a_bar_without_colour_has_a_letter_for_each_part() {
        let parts = [
            part("Messages", 10, 500, StatsTone::Plain),
            part("Tool results", 10, 300, StatsTone::Shell),
            part("Tools", 10, 100, StatsTone::Agent),
            part("Memory", 10, 50, StatsTone::Warn),
            part("Vocabulary", 10, 50, StatsTone::Number),
        ];
        assert_eq!(letters(&parts), ['M', 'T', 'O', 'E', 'V']);
        let spans = bar_at(&parts, 20, NONE);
        let t: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(t.chars().count(), 20);
        assert!(!t.contains('\u{2588}'));
        for letter in ['M', 'T', 'O', 'E', 'V'] {
            assert!(t.contains(letter), "{letter}");
        }
    }
}
