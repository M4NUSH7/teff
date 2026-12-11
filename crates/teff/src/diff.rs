//! Stacked diff renderer (ADR 0008 A.2): each run of changed lines as its old lines above its
//! new lines, unchanged lines once, from column 0 across the full width. Styles name roles; the
//! shell maps them to the palette. Lines keep their syntax colour (the file's grammar, when there
//! is one) on the line backgrounds, which cover the number, gutter and text only: a row is never
//! padded to the width, so a terminal's reflow on resize has nothing to tear.

use similar::{ChangeTag, DiffTag, TextDiff};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::transcript::{Lang, Style, Tok};
use crate::tui::highlight;

#[derive(Clone, Debug)]
pub struct DiffInput {
    pub path: String,
    pub old: String,
    pub new: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffStyle {
    Plain,
    /// A syntax token on an unchanged line.
    Syntax(Tok),
    Dim,
    LineNo,
    /// The line number of a removed or added line (on the line's background).
    LineNoRemoved,
    LineNoAdded,
    GutterRemoved,
    GutterAdded,
    /// Removed or added text, with its syntax token.
    Removed(Option<Tok>),
    Added(Option<Tok>),
    /// The changed words of a removed or added line.
    RemovedSpan(Option<Tok>),
    AddedSpan(Option<Tok>),
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSpan {
    pub text: String,
    pub style: DiffStyle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow {
    pub spans: Vec<DiffSpan>,
}

struct Side {
    number: usize,
    gutter: char,
    spans: Vec<DiffSpan>,
}

enum Row {
    Message(String),
    HunkSep,
    Pair {
        left: Option<Side>,
        right: Option<Side>,
    },
}

pub struct DiffView {
    rows: Vec<Row>,
    message: Option<String>,
    ln_width: usize,
    width: u16,
    offset: u16,
}

impl DiffView {
    pub fn new(input: &DiffInput, width: u16) -> Self {
        let _ = &input.path;
        if input.old.contains('\0') || input.new.contains('\0') {
            return Self::message("binary file", width);
        }
        let old_lines = normalize_lines(&input.old);
        let new_lines = normalize_lines(&input.new);
        if old_lines == new_lines {
            return Self::message("no changes", width);
        }
        let ln_width = old_lines
            .len()
            .max(new_lines.len())
            .max(1)
            .to_string()
            .len();
        let mut rows = if old_lines.is_empty() {
            new_file_rows(&new_lines)
        } else if new_lines.is_empty() {
            deleted_file_rows(&old_lines)
        } else {
            diff_rows(&old_lines, &new_lines)
        };
        let old_toks = line_toks(&input.path, &old_lines);
        let new_toks = line_toks(&input.path, &new_lines);
        for row in &mut rows {
            if let Row::Pair { left, right } = row {
                paint_side(left.as_mut(), old_toks.as_deref());
                paint_side(right.as_mut(), new_toks.as_deref());
            }
        }
        Self {
            rows: cap_rows(rows),
            message: None,
            ln_width,
            width,
            offset: 0,
        }
    }

    /// Lines added and removed between the two texts.
    pub fn counts(input: &DiffInput) -> (usize, usize) {
        let old = normalize_lines(&input.old).join("\n");
        let new = normalize_lines(&input.new).join("\n");
        let diff = TextDiff::from_lines(&old, &new);
        let mut added = 0;
        let mut removed = 0;
        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Insert => added += 1,
                ChangeTag::Delete => removed += 1,
                ChangeTag::Equal => {}
            }
        }
        (added, removed)
    }

    /// The rows at the current offset: each run of changed lines as its old lines above its new
    /// lines, unchanged lines once (with their new numbers). A row is as wide as its content, at
    /// most `width` columns.
    pub fn lines(&self) -> Vec<DiffRow> {
        if self.width < 24 {
            return vec![message_row("diff too narrow", self.width)];
        }
        if let Some(msg) = &self.message {
            return vec![message_row(msg, self.width)];
        }
        let width = usize::from(self.width);
        let offset = usize::from(self.offset);
        let row_of = |side: &Side| DiffRow {
            spans: render_side(side, width, self.ln_width, offset),
        };
        let mut out = Vec::new();
        let mut old: Vec<&Side> = Vec::new();
        let mut new: Vec<&Side> = Vec::new();
        let flush = |out: &mut Vec<DiffRow>, old: &mut Vec<&Side>, new: &mut Vec<&Side>| {
            out.extend(old.drain(..).map(row_of));
            out.extend(new.drain(..).map(row_of));
        };
        for row in &self.rows {
            match row {
                Row::Pair { left, right } if changed(left.as_ref()) || changed(right.as_ref()) => {
                    old.extend(left.as_ref());
                    new.extend(right.as_ref());
                }
                Row::Pair { left, right } => {
                    flush(&mut out, &mut old, &mut new);
                    if let Some(side) = right.as_ref().or(left.as_ref()) {
                        out.push(row_of(side));
                    }
                }
                Row::HunkSep => {
                    flush(&mut out, &mut old, &mut new);
                    out.push(DiffRow {
                        spans: vec![span("\u{22ef}", DiffStyle::Separator)],
                    });
                }
                Row::Message(msg) => {
                    flush(&mut out, &mut old, &mut new);
                    out.push(message_row(msg, self.width));
                }
            }
        }
        flush(&mut out, &mut old, &mut new);
        if out.len() > MAX_ROWS {
            let more = out.len() - (MAX_ROWS - 1);
            out.truncate(MAX_ROWS - 1);
            out.push(message_row(
                &format!("\u{2026} {more} more rows"),
                self.width,
            ));
        }
        out
    }

    /// The text columns of a row: the width less the number and gutter.
    fn text_width(&self) -> usize {
        usize::from(self.width).saturating_sub(self.ln_width + 3)
    }

    pub fn clipped(&self) -> bool {
        if self.message.is_some() || self.width < 24 {
            return false;
        }
        let text = self.text_width();
        self.rows.iter().any(|row| match row {
            Row::Pair { left, right } => {
                side_overflows(left.as_ref(), text) || side_overflows(right.as_ref(), text)
            }
            Row::Message(msg) => UnicodeWidthStr::width(msg.as_str()) > usize::from(self.width),
            Row::HunkSep => false,
        })
    }

    pub fn scroll(&mut self, delta: i32) {
        let next = i32::from(self.offset).saturating_add(delta);
        self.offset = next.clamp(0, i32::from(self.max_offset())) as u16;
    }

    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the view's API; the shell's tests read it")
    )]
    pub fn offset(&self) -> u16 {
        self.offset
    }

    pub fn resize(&mut self, width: u16) {
        self.width = width;
        let max = self.max_offset();
        if self.offset > max {
            self.offset = max;
        }
    }

    fn max_offset(&self) -> u16 {
        if self.message.is_some() || self.width < 24 {
            return 0;
        }
        let text = self.text_width();
        let mut max = 0usize;
        for row in &self.rows {
            if let Row::Pair { left, right } = row {
                max = max.max(side_max_offset(left.as_ref(), text));
                max = max.max(side_max_offset(right.as_ref(), text));
            }
        }
        u16::try_from(max).unwrap_or(u16::MAX)
    }

    fn message(msg: &str, width: u16) -> Self {
        Self {
            rows: Vec::new(),
            message: Some(msg.to_string()),
            ln_width: 1,
            width,
            offset: 0,
        }
    }
}

/// Syntax tokens of each line: byte ranges and their class. `None` without a grammar.
type LineTok = Vec<(usize, usize, Tok)>;
type LineToks = Vec<LineTok>;

fn line_toks(path: &str, lines: &[String]) -> Option<LineToks> {
    let lang = Lang::from_path(path)?;
    if lines.is_empty() {
        return None;
    }
    let lit = highlight::highlight(lang, &lines.join("\n"));
    if lit.len() > lines.len() {
        return None;
    }
    let mut out: LineToks = lit
        .iter()
        .map(|spans| {
            let mut at = 0;
            spans
                .iter()
                .filter_map(|s| {
                    let start = at;
                    at += s.text.len();
                    match s.style {
                        Style::Tok(t) => Some((start, at, t)),
                        _ => None,
                    }
                })
                .collect()
        })
        .collect();
    out.resize(lines.len(), Vec::new());
    Some(out)
}

/// `style` carrying the syntax token `tok`.
fn with_tok(style: DiffStyle, tok: Option<Tok>) -> DiffStyle {
    match style {
        DiffStyle::Plain => tok.map_or(DiffStyle::Plain, DiffStyle::Syntax),
        DiffStyle::Added(_) => DiffStyle::Added(tok),
        DiffStyle::Removed(_) => DiffStyle::Removed(tok),
        DiffStyle::AddedSpan(_) => DiffStyle::AddedSpan(tok),
        DiffStyle::RemovedSpan(_) => DiffStyle::RemovedSpan(tok),
        other => other,
    }
}

/// Splits a side's spans at its line's token boundaries and gives each piece its token.
fn paint_side(side: Option<&mut Side>, toks: Option<&[LineTok]>) {
    let (Some(side), Some(toks)) = (side, toks) else {
        return;
    };
    let Some(line) = side.number.checked_sub(1).and_then(|i| toks.get(i)) else {
        return;
    };
    if line.is_empty() {
        return;
    }
    let mut out = Vec::new();
    let mut at = 0;
    for sp in &side.spans {
        let (start, end) = (at, at + sp.text.len());
        at = end;
        let mut cuts = vec![start, end];
        for &(a, b, _) in line {
            for c in [a, b] {
                if c > start && c < end {
                    cuts.push(c);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let tok = line
                .iter()
                .find(|t| t.0 <= w[0] && w[1] <= t.1)
                .map(|t| t.2);
            let Some(text) = sp.text.get(w[0] - start..w[1] - start) else {
                return;
            };
            out.push(span(text, with_tok(sp.style, tok)));
        }
    }
    side.spans = coalesce(out);
}

/// The style of the space between a line's number, gutter and text: its line's background.
fn fill_of(gutter: char) -> DiffStyle {
    match gutter {
        '-' => DiffStyle::Removed(None),
        '+' => DiffStyle::Added(None),
        _ => DiffStyle::Plain,
    }
}

/// Rows a diff shows at most, the last one saying how many more there were.
const MAX_ROWS: usize = 400;

/// True for a side that is a removed or added line.
fn changed(side: Option<&Side>) -> bool {
    side.is_some_and(|s| s.gutter != ' ')
}

fn normalize_lines(s: &str) -> Vec<String> {
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    let s = s.replace('\t', "    ");
    let mut lines: Vec<String> = s.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

fn cap_rows(mut rows: Vec<Row>) -> Vec<Row> {
    if rows.len() <= MAX_ROWS {
        return rows;
    }
    let more = rows.len() - (MAX_ROWS - 1);
    rows.truncate(MAX_ROWS - 1);
    rows.push(Row::Message(format!("… {more} more rows")));
    rows
}

fn new_file_rows(new_lines: &[String]) -> Vec<Row> {
    new_lines
        .iter()
        .enumerate()
        .map(|(i, line)| Row::Pair {
            left: None,
            right: Some(Side {
                number: i + 1,
                gutter: '+',
                spans: vec![span(line, DiffStyle::Added(None))],
            }),
        })
        .collect()
}

fn deleted_file_rows(old_lines: &[String]) -> Vec<Row> {
    old_lines
        .iter()
        .enumerate()
        .map(|(i, line)| Row::Pair {
            left: Some(Side {
                number: i + 1,
                gutter: '-',
                spans: vec![span(line, DiffStyle::Removed(None))],
            }),
            right: None,
        })
        .collect()
}

fn diff_rows(old_lines: &[String], new_lines: &[String]) -> Vec<Row> {
    let old_text = old_lines.join("\n");
    let new_text = new_lines.join("\n");
    let diff = TextDiff::from_lines(&old_text, &new_text);
    let mut rows = Vec::new();
    for (hunk_i, group) in diff.grouped_ops(3).into_iter().enumerate() {
        if hunk_i > 0 {
            rows.push(Row::HunkSep);
        }
        for op in group {
            match op.tag() {
                DiffTag::Equal => {
                    for (oi, ni) in op.old_range().zip(op.new_range()) {
                        rows.push(Row::Pair {
                            left: Some(equal_side(oi, &old_lines[oi])),
                            right: Some(equal_side(ni, &new_lines[ni])),
                        });
                    }
                }
                DiffTag::Delete => {
                    for oi in op.old_range() {
                        rows.push(Row::Pair {
                            left: Some(removed_side(oi, &old_lines[oi])),
                            right: None,
                        });
                    }
                }
                DiffTag::Insert => {
                    for ni in op.new_range() {
                        rows.push(Row::Pair {
                            left: None,
                            right: Some(added_side(ni, &new_lines[ni])),
                        });
                    }
                }
                DiffTag::Replace => {
                    let old_idx: Vec<usize> = op.old_range().collect();
                    let new_idx: Vec<usize> = op.new_range().collect();
                    let n = old_idx.len().max(new_idx.len());
                    for i in 0..n {
                        let paired = i < old_idx.len() && i < new_idx.len();
                        let (left_spans, right_spans) = if paired {
                            inline_pair(&old_lines[old_idx[i]], &new_lines[new_idx[i]])
                        } else {
                            (Vec::new(), Vec::new())
                        };
                        let left = old_idx.get(i).map(|&oi| Side {
                            number: oi + 1,
                            gutter: '-',
                            spans: if paired {
                                left_spans
                            } else {
                                vec![span(&old_lines[oi], DiffStyle::Removed(None))]
                            },
                        });
                        let right = new_idx.get(i).map(|&ni| Side {
                            number: ni + 1,
                            gutter: '+',
                            spans: if paired {
                                right_spans
                            } else {
                                vec![span(&new_lines[ni], DiffStyle::Added(None))]
                            },
                        });
                        rows.push(Row::Pair { left, right });
                    }
                }
            }
        }
    }
    rows
}

fn equal_side(idx: usize, line: &str) -> Side {
    Side {
        number: idx + 1,
        gutter: ' ',
        spans: vec![span(line, DiffStyle::Plain)],
    }
}

fn removed_side(idx: usize, line: &str) -> Side {
    Side {
        number: idx + 1,
        gutter: '-',
        spans: vec![span(line, DiffStyle::Removed(None))],
    }
}

fn added_side(idx: usize, line: &str) -> Side {
    Side {
        number: idx + 1,
        gutter: '+',
        spans: vec![span(line, DiffStyle::Added(None))],
    }
}

fn inline_pair(old: &str, new: &str) -> (Vec<DiffSpan>, Vec<DiffSpan>) {
    let diff = TextDiff::from_words(old, new);
    let mut equal_chars = 0usize;
    let mut left = Vec::new();
    let mut right = Vec::new();
    for change in diff.iter_all_changes() {
        let value = change.value();
        match change.tag() {
            ChangeTag::Equal => {
                equal_chars += value.chars().count();
                push_span(&mut left, value, DiffStyle::Removed(None));
                push_span(&mut right, value, DiffStyle::Added(None));
            }
            ChangeTag::Delete => push_span(&mut left, value, DiffStyle::RemovedSpan(None)),
            ChangeTag::Insert => push_span(&mut right, value, DiffStyle::AddedSpan(None)),
        }
    }
    let old_n = old.chars().count();
    let new_n = new.chars().count();
    if equal_chars < old_n / 2 || equal_chars < new_n / 2 {
        return (
            vec![span(old, DiffStyle::Removed(None))],
            vec![span(new, DiffStyle::Added(None))],
        );
    }
    peel_common_prefix(&mut left, &mut right);
    peel_common_suffix(&mut left, &mut right);
    left.retain(|s| !s.text.is_empty());
    right.retain(|s| !s.text.is_empty());
    (coalesce(left), coalesce(right))
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn common_suffix_chars(a: &str, b: &str) -> usize {
    a.chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

fn peel_common_prefix(left: &mut Vec<DiffSpan>, right: &mut Vec<DiffSpan>) {
    let Some(li) = left
        .iter()
        .position(|s| s.style == DiffStyle::RemovedSpan(None))
    else {
        return;
    };
    let Some(ri) = right
        .iter()
        .position(|s| s.style == DiffStyle::AddedSpan(None))
    else {
        return;
    };
    let n = common_prefix_chars(&left[li].text, &right[ri].text);
    if n == 0 {
        return;
    }
    let prefix: String = left[li].text.chars().take(n).collect();
    left[li].text = left[li].text.chars().skip(n).collect();
    right[ri].text = right[ri].text.chars().skip(n).collect();
    left.insert(li, span(&prefix, DiffStyle::Removed(None)));
    right.insert(ri, span(&prefix, DiffStyle::Added(None)));
}

fn peel_common_suffix(left: &mut Vec<DiffSpan>, right: &mut Vec<DiffSpan>) {
    let Some(li) = left
        .iter()
        .rposition(|s| s.style == DiffStyle::RemovedSpan(None))
    else {
        return;
    };
    let Some(ri) = right
        .iter()
        .rposition(|s| s.style == DiffStyle::AddedSpan(None))
    else {
        return;
    };
    let n = common_suffix_chars(&left[li].text, &right[ri].text);
    if n == 0 {
        return;
    }
    let l_len = left[li].text.chars().count();
    let r_len = right[ri].text.chars().count();
    if n >= l_len || n >= r_len {
        return;
    }
    let suffix: String = left[li].text.chars().skip(l_len - n).collect();
    left[li].text = left[li].text.chars().take(l_len - n).collect();
    right[ri].text = right[ri].text.chars().take(r_len - n).collect();
    left.insert(li + 1, span(&suffix, DiffStyle::Removed(None)));
    right.insert(ri + 1, span(&suffix, DiffStyle::Added(None)));
}

fn span(text: &str, style: DiffStyle) -> DiffSpan {
    DiffSpan {
        text: text.to_string(),
        style,
    }
}

fn push_span(out: &mut Vec<DiffSpan>, text: &str, style: DiffStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
        return;
    }
    out.push(span(text, style));
}

fn side_overflows(side: Option<&Side>, text_w: usize) -> bool {
    side.is_some_and(|s| spans_cols(&s.spans) > text_w)
}

fn side_max_offset(side: Option<&Side>, text_w: usize) -> usize {
    let Some(side) = side else {
        return 0;
    };
    let t = spans_cols(&side.spans);
    if text_w == 0 {
        return t;
    }
    if t <= text_w { 0 } else { t + 1 - text_w }
}

/// One line as a row of at most `width` columns: number, gutter, then its text from `offset`.
fn render_side(side: &Side, width: usize, ln_width: usize, offset: usize) -> Vec<DiffSpan> {
    let prefix_w = ln_width + 3;
    let mut spans = prefix_spans(side, ln_width);
    if prefix_w >= width {
        return clip_text(&spans, 0, width);
    }
    spans.extend(clip_text(&side.spans, offset, width - prefix_w));
    let mut spans = coalesce(spans);
    // an unchanged line has no background: its blank end is not part of the row
    if side.gutter == ' '
        && let Some(last) = spans.last_mut()
        && last.style == DiffStyle::Plain
    {
        last.text.truncate(last.text.trim_end().len());
        if last.text.is_empty() {
            spans.pop();
        }
    }
    spans
}

fn prefix_spans(side: &Side, ln_width: usize) -> Vec<DiffSpan> {
    let (gutter_style, number_style) = match side.gutter {
        '-' => (DiffStyle::GutterRemoved, DiffStyle::LineNoRemoved),
        '+' => (DiffStyle::GutterAdded, DiffStyle::LineNoAdded),
        _ => (DiffStyle::Plain, DiffStyle::LineNo),
    };
    let fill = fill_of(side.gutter);
    vec![
        DiffSpan {
            text: format!("{:>ln_width$}", side.number),
            style: number_style,
        },
        span(" ", fill),
        DiffSpan {
            text: side.gutter.to_string(),
            style: gutter_style,
        },
        span(" ", fill),
    ]
}

fn message_row(msg: &str, width: u16) -> DiffRow {
    DiffRow {
        spans: clip_text(&[span(msg, DiffStyle::Dim)], 0, usize::from(width)),
    }
}

fn spans_cols(spans: &[DiffSpan]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.text.as_str()))
        .sum()
}

fn coalesce(spans: Vec<DiffSpan>) -> Vec<DiffSpan> {
    let mut out: Vec<DiffSpan> = Vec::new();
    for sp in spans {
        if sp.text.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.style == sp.style
        {
            last.text.push_str(&sp.text);
            continue;
        }
        out.push(sp);
    }
    out
}

struct Unit {
    text: String,
    cols: usize,
    style: DiffStyle,
}

/// The text of `spans` from column `offset`, cut to `width` columns: `…` marks text hidden on
/// either side. Not padded: a short text stays short.
fn clip_text(spans: &[DiffSpan], offset: usize, width: usize) -> Vec<DiffSpan> {
    if width == 0 {
        return Vec::new();
    }
    let mut units: Vec<Unit> = Vec::new();
    for sp in spans {
        for c in sp.text.chars() {
            let cols = UnicodeWidthChar::width(c).unwrap_or(0);
            if cols == 0 {
                if let Some(last) = units.last_mut() {
                    last.text.push(c);
                }
                continue;
            }
            units.push(Unit {
                text: c.to_string(),
                cols,
                style: sp.style,
            });
        }
    }
    let mut skipped = 0usize;
    let mut idx = 0usize;
    while idx < units.len() && skipped + units[idx].cols <= offset {
        skipped += units[idx].cols;
        idx += 1;
    }
    if skipped < offset && idx < units.len() {
        skipped += units[idx].cols;
        idx += 1;
    }
    let hidden_left = offset > 0 && skipped > 0;
    let mut out = Vec::new();
    let mut used = 0usize;
    if hidden_left {
        push_span(&mut out, "…", DiffStyle::Dim);
        used += 1;
        if used >= width {
            return coalesce(out);
        }
    }
    let rest: usize = units[idx..].iter().map(|u| u.cols).sum();
    let budget = width - used;
    if rest <= budget {
        for u in &units[idx..] {
            push_span(&mut out, &u.text, u.style);
        }
    } else {
        let fill_to = width - 1;
        while idx < units.len() {
            let u = &units[idx];
            if used + u.cols <= fill_to {
                push_span(&mut out, &u.text, u.style);
                used += u.cols;
                idx += 1;
            } else {
                break;
            }
        }
        push_span(&mut out, "…", DiffStyle::Dim);
    }
    coalesce(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(old: &str, new: &str) -> DiffInput {
        DiffInput {
            path: "src/auth/refresh.ts".into(),
            old: old.into(),
            new: new.into(),
        }
    }

    fn row_text(row: &DiffRow) -> String {
        row.spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn row_cols(row: &DiffRow) -> usize {
        spans_cols(&row.spans)
    }

    fn texts(view: &DiffView) -> Vec<String> {
        view.lines().iter().map(row_text).collect()
    }

    /// No row is wider than `width`, and none ends in padding: its last span is text, `…`, or
    /// part of a line's number and gutter.
    fn assert_unpadded(view: &DiffView, width: u16) {
        for row in view.lines() {
            assert!(row_cols(&row) <= usize::from(width), "{}", row_text(&row));
            let last = row.spans.last().expect("a row has spans");
            assert!(
                !(last.style == DiffStyle::Plain && last.text.trim().is_empty()),
                "padded row {:?}",
                row_text(&row)
            );
            assert!(
                !last.text.ends_with(' ')
                    || matches!(
                        last.style,
                        DiffStyle::Removed(_) | DiffStyle::Added(_) | DiffStyle::Plain
                    ),
                "{row:?}"
            );
        }
    }

    fn plan17_old() -> &'static str {
        "const t = sign(user)\nreturn { token: t }\n}"
    }

    fn plan17_new() -> &'static str {
        "const t = sign(user)\nreturn { token: t, refresh: r }\n}"
    }

    const PLAN17: [&str; 4] = [
        "1   const t = sign(user)",
        "2 - return { token: t }",
        "2 + return { token: t, refresh: r }",
        "3   }",
    ];

    #[test]
    fn the_plan_17_sample_is_stacked_and_unpadded_at_every_width() {
        for width in [60u16, 82, 83, 90, 200] {
            let view = DiffView::new(&input(plan17_old(), plan17_new()), width);
            assert_eq!(texts(&view), PLAN17, "at {width}");
            assert_unpadded(&view, width);
        }
        let view = DiffView::new(&input(plan17_old(), plan17_new()), 90);
        let rows = view.lines();
        let added: String = rows[2]
            .spans
            .iter()
            .filter(|s| matches!(s.style, DiffStyle::AddedSpan(_)))
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(added, ", refresh: r");
        assert!(
            rows[2]
                .spans
                .iter()
                .any(|s| matches!(s.style, DiffStyle::Added(_)) && s.text.contains("return"))
        );
        assert!(rows[1].spans.iter().any(|s| s.style == DiffStyle::GutterRemoved));
    }

    #[test]
    fn a_new_file_starts_at_column_zero_on_a_wide_terminal() {
        // the side-by-side layout put a written file's lines in the right half
        let view = DiffView::new(&input("", "alpha\nbeta"), 200);
        assert_eq!(texts(&view), ["1 + alpha", "2 + beta"]);
        for row in view.lines() {
            assert_eq!(row.spans[0].style, DiffStyle::LineNoAdded);
            assert!(row.spans.iter().any(|s| s.style == DiffStyle::GutterAdded));
        }
        assert_unpadded(&view, 200);
    }

    #[test]
    fn a_replace_block_puts_its_old_lines_above_its_new_ones() {
        let view = DiffView::new(&input("one\ntwo\nthree", "only"), 90);
        assert_eq!(texts(&view), ["1 - one", "2 - two", "3 - three", "1 + only"]);
        assert_unpadded(&view, 90);
    }

    #[test]
    fn two_hunks_get_a_separator_row() {
        let mut old = String::from("keep\nchange-a\n");
        let mut new = String::from("keep\nchange-b\n");
        for i in 0..12 {
            let line = format!("ctx{i}\n");
            old.push_str(&line);
            new.push_str(&line);
        }
        old.push_str("tail-a\nend");
        new.push_str("tail-b\nend");
        let view = DiffView::new(&input(&old, &new), 80);
        let rows = view.lines();
        let sep: Vec<&DiffRow> = rows.iter().filter(|r| row_text(r) == "\u{22ef}").collect();
        assert_eq!(sep.len(), 1, "{:?}", texts(&view));
        assert_eq!(sep[0].spans[0].style, DiffStyle::Separator);
        assert_unpadded(&view, 80);
    }

    #[test]
    fn changed_runs_put_old_lines_above_new_ones_with_their_backgrounds() {
        let view = DiffView::new(&input("keep\na\nb\nend", "keep\nx\ny\nz\nend"), 40);
        assert_eq!(
            texts(&view),
            [
                "1   keep", "2 - a", "3 - b", "2 + x", "3 + y", "4 + z", "5   end"
            ]
        );
        let rows = view.lines();
        assert!(
            rows[1].spans.iter().all(|s| !matches!(
                s.style,
                DiffStyle::Plain | DiffStyle::Added(_) | DiffStyle::GutterAdded
            )),
            "a removed row is on the removed background: {:?}",
            rows[1]
        );
        assert!(
            rows[3]
                .spans
                .iter()
                .any(|s| s.style == DiffStyle::GutterAdded)
        );
        assert!(
            rows[3]
                .spans
                .last()
                .is_some_and(|s| matches!(s.style, DiffStyle::Added(_) | DiffStyle::AddedSpan(_)))
        );
        assert_unpadded(&view, 40);
    }

    #[test]
    fn diff_new_deleted_identical_binary() {
        let neu = DiffView::new(&input("", "alpha\nbeta"), 40);
        assert_eq!(texts(&neu), ["1 + alpha", "2 + beta"]);

        let del = DiffView::new(&input("alpha\nbeta", ""), 40);
        assert_eq!(texts(&del), ["1 - alpha", "2 - beta"]);
        for row in del.lines() {
            assert!(
                row.spans
                    .iter()
                    .any(|s| s.style == DiffStyle::GutterRemoved)
            );
        }

        let same = DiffView::new(&input("hello\n", "hello"), 40);
        assert_eq!(texts(&same), ["no changes"]);
        assert_eq!(same.lines()[0].spans[0].style, DiffStyle::Dim);

        let bin = DiffView::new(&input("a\0b", "a"), 40);
        assert_eq!(texts(&bin), ["binary file"]);
        assert_eq!(bin.lines()[0].spans[0].style, DiffStyle::Dim);

        for view in [&neu, &del, &same, &bin] {
            assert_unpadded(view, 40);
        }
    }

    #[test]
    fn diff_tabs_and_newlines() {
        let view = DiffView::new(&input("", "\txyz"), 40);
        assert_eq!(texts(&view), ["1 +     xyz"]);
        let same = DiffView::new(&input("a\tb", "a    b"), 40);
        assert_eq!(texts(&same), ["no changes"]);
        let crlf = DiffView::new(&input("a\r\nb", "a\nb"), 40);
        assert_eq!(texts(&crlf), ["no changes"]);
    }

    #[test]
    fn diff_cjk_clip_does_not_split_char() {
        let line = "中".repeat(20);
        let view = DiffView::new(&input("", &line), 24);
        assert!(view.clipped());
        let text = row_text(&view.lines()[0]);
        // a clipped row ends at the width or one column short of a wide character
        let cols = UnicodeWidthStr::width(text.as_str());
        assert!(cols == 24 || cols == 23, "{cols}: {text:?}");
        assert!(text.ends_with('…'));
        assert!(!text.contains('\u{fffd}'));
        assert_unpadded(&view, 24);
    }

    #[test]
    fn diff_scroll_clamps_and_leading_ellipsis() {
        let line = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let mut view = DiffView::new(&input("", line), 40);
        assert!(view.clipped());
        assert_eq!(view.offset(), 0);
        let at0 = row_text(&view.lines()[0]);
        assert!(at0.ends_with('…'), "{at0:?}");
        assert!(at0.starts_with("1 + abc"), "no leading … at offset 0: {at0:?}");
        assert_eq!(row_cols(&view.lines()[0]), 40, "a clipped row fills the width");

        view.scroll(-10);
        assert_eq!(view.offset(), 0);

        view.scroll(1);
        assert_eq!(view.offset(), 1);
        let at1 = row_text(&view.lines()[0]);
        assert!(
            at1.starts_with("1 + …"),
            "numbers and gutter never scroll: {at1:?}"
        );

        view.scroll(10_000);
        let clamped = view.offset();
        assert!(clamped > 1);
        view.scroll(1);
        assert_eq!(view.offset(), clamped);
        let end = row_text(&view.lines()[0]);
        assert!(end.ends_with("XYZ"), "the end is reachable: {end:?}");

        view.resize(80);
        assert!(view.offset() <= view.max_offset());
        assert_unpadded(&view, 80);
    }

    #[test]
    fn no_row_is_wider_than_the_view_or_padded() {
        let fixtures = [
            input(plan17_old(), plan17_new()),
            input("one\ntwo\nthree", "only"),
            input("", "alpha\nbeta"),
            input("alpha\nbeta", ""),
            input("hello", "hello"),
            input("a\0", "b"),
            input("", &"中".repeat(12)),
            input("", &"x".repeat(80)),
            input("a\n\nb", "a\n\nc"),
        ];
        for width in [24u16, 40, 80, 200] {
            for fix in &fixtures {
                let view = DiffView::new(fix, width);
                assert_unpadded(&view, width);
            }
        }
    }

    #[test]
    fn diff_400_row_cap_and_narrow_width() {
        let body = (0..500)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let view = DiffView::new(&input("", &body), 80);
        let lines = view.lines();
        assert_eq!(lines.len(), 400);
        let last = row_text(&lines[399]);
        assert_eq!(last, "… 101 more rows");
        assert_eq!(lines[399].spans[0].style, DiffStyle::Dim);
        assert_unpadded(&view, 80);

        let narrow = DiffView::new(&input(plan17_old(), plan17_new()), 23);
        let rows = narrow.lines();
        assert_eq!(rows.len(), 1);
        assert_eq!(row_text(&rows[0]), "diff too narrow");
        assert_eq!(rows[0].spans[0].style, DiffStyle::Dim);
    }
}
