//! CommonMark → styled lines for findings and questions.

use std::borrow::Cow;
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, TextMergeStream};

use unicode_width::UnicodeWidthStr;

use super::highlight;
use crate::transcript::{Lang, Span, Style, paths, styled};

const OPTIONS: Options = Options::ENABLE_STRIKETHROUGH;
/// Columns assumed when the caller does not say.
#[cfg(test)]
const DEFAULT_WIDTH: u16 = 80;
/// The left edge of a code block.
const EDGE: &str = "\u{2502} ";

/// Renders `src` for 80 columns; each returned item is one line.
#[cfg(test)]
pub fn render(src: &str) -> Vec<Vec<Span>> {
    render_at(src, DEFAULT_WIDTH)
}

/// Renders `src` for `width` columns (a code block's header puts the language at the right
/// edge); each returned item is one line. Blocks are separated by one blank line except inside
/// lists.
pub fn render_at(src: &str, width: u16) -> Vec<Vec<Span>> {
    let src = keep_path_backslashes(src);
    let mut r = Renderer {
        width: usize::from(width),
        ..Renderer::default()
    };
    for event in TextMergeStream::new(Parser::new_ext(&src, OPTIONS)) {
        r.event(event);
    }
    r.finish()
}

/// Doubles every backslash of a path-like token outside code, so CommonMark keeps it: a
/// Windows path such as `E:\p\.teff\a.json` would otherwise lose the `\` before `.`.
/// A backslash anywhere else still escapes markdown punctuation.
fn keep_path_backslashes(src: &str) -> Cow<'_, str> {
    if !src.contains('\\') {
        return Cow::Borrowed(src);
    }
    let code: Vec<Range<usize>> = Parser::new_ext(src, OPTIONS)
        .into_offset_iter()
        .filter(|(ev, _)| matches!(ev, Event::Code(_) | Event::Start(Tag::CodeBlock(_))))
        .map(|(_, range)| range)
        .collect();
    // emphasis and strikethrough marks around a path are not part of it; ASCII for ASCII
    // keeps the byte offsets
    let probe: String = src
        .chars()
        .map(|c| if matches!(c, '*' | '~') { ' ' } else { c })
        .collect();
    let mut out = String::with_capacity(src.len() + 8);
    let mut at = 0;
    for r in paths(&probe) {
        let in_code = code.iter().any(|c| c.start < r.end && r.start < c.end);
        if in_code || !src[r.clone()].contains('\\') {
            continue;
        }
        out.push_str(&src[at..r.start]);
        out.push_str(&src[r.clone()].replace('\\', "\\\\"));
        at = r.end;
    }
    if at == 0 {
        return Cow::Borrowed(src);
    }
    out.push_str(&src[at..]);
    Cow::Owned(out)
}

struct ListCtx {
    next: Option<u64>,
}

#[derive(Default)]
struct Renderer {
    out: Vec<Vec<Span>>,
    cur: Vec<Span>,
    /// The line has its prefix.
    started: bool,
    lists: Vec<ListCtx>,
    quote: usize,
    bold: u32,
    /// A bullet waiting for the first line of an item.
    bullet: Option<String>,
    code: Option<(String, String)>,
    links: Vec<String>,
    width: usize,
}

/// The language and the file a fence's info string names: `rust`, `rust src/a.rs` or
/// `rust:src/a.rs`.
fn fence_info(info: &str) -> (String, Option<String>) {
    let mut words = info.split_whitespace();
    let first = words.next().unwrap_or("");
    if let Some((lang, file)) = first.split_once(':')
        && !file.is_empty()
    {
        return (lang.to_ascii_lowercase(), Some(file.to_owned()));
    }
    let file = words
        .next()
        .filter(|w| w.contains(['.', '/', '\\']))
        .map(str::to_owned);
    (first.to_ascii_lowercase(), file)
}

impl Renderer {
    fn style(&self) -> Style {
        if self.bold > 0 {
            Style::Bold
        } else if self.quote > 0 {
            Style::Dim
        } else {
            Style::Plain
        }
    }

    fn indent(&self) -> String {
        "  ".repeat(self.lists.len().saturating_sub(1))
    }

    fn begin(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        for _ in 0..self.quote {
            self.cur.push(Span::new("> ", Style::Dim));
        }
        let indent = self.indent();
        match self.bullet.take() {
            Some(b) => self.cur.push(Span::plain(format!("{indent}{b}"))),
            None if !self.lists.is_empty() => {
                self.cur.push(Span::plain(format!("{indent}  ")));
            }
            None => {}
        }
    }

    fn end_line(&mut self) {
        if self.started {
            self.out.push(std::mem::take(&mut self.cur));
            self.started = false;
        }
    }

    fn gap(&mut self) {
        self.end_line();
        if !self.out.is_empty()
            && self.lists.is_empty()
            && self.out.last().is_some_and(|l| !l.is_empty())
        {
            self.out.push(Vec::new());
        }
    }

    fn text(&mut self, text: &str) {
        self.begin();
        let style = self.style();
        if style == Style::Plain {
            self.cur.extend(styled(text));
        } else {
            self.cur.push(Span::new(text, style));
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => match self.code.as_mut() {
                Some((_, buf)) => buf.push_str(&t),
                None => self.text(&t),
            },
            Event::Code(t) => {
                self.begin();
                self.cur.push(Span::new(t.to_string(), Style::Code(None)));
            }
            Event::Html(t) | Event::InlineHtml(t) => self.text(&t),
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => {
                self.end_line();
            }
            Event::Rule => {
                self.gap();
                self.begin();
                self.cur.push(Span::new("---", Style::Dim));
                self.end_line();
            }
            Event::TaskListMarker(done) => self.text(if done { "[x] " } else { "[ ] " }),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if self.lists.is_empty() {
                    self.gap();
                }
            }
            Tag::Heading { .. } => {
                self.gap();
                self.bold += 1;
            }
            Tag::BlockQuote(_) => {
                self.gap();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.gap();
                let info = match kind {
                    CodeBlockKind::Fenced(info) => info.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((info, String::new()));
            }
            Tag::List(first) => {
                if self.lists.is_empty() {
                    self.gap();
                } else {
                    self.end_line();
                }
                self.lists.push(ListCtx { next: first });
            }
            Tag::Item => {
                self.end_line();
                let bullet = match self.lists.last_mut() {
                    Some(ListCtx { next: Some(n) }) => {
                        let b = format!("{n}. ");
                        *n += 1;
                        b
                    }
                    _ => "- ".to_owned(),
                };
                self.bullet = Some(bullet);
            }
            Tag::Emphasis | Tag::Strong => self.bold += 1,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push(dest_url.to_string());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.end_line(),
            TagEnd::Heading(_) => {
                self.end_line();
                self.bold = self.bold.saturating_sub(1);
            }
            TagEnd::BlockQuote(_) => {
                self.end_line();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some((info, body)) = self.code.take() {
                    self.code_block(&info, &body);
                }
            }
            TagEnd::List(_) => {
                self.end_line();
                self.lists.pop();
            }
            TagEnd::Item => self.end_line(),
            TagEnd::Emphasis | TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Link | TagEnd::Image => {
                if let Some(url) = self.links.pop() {
                    self.begin();
                    self.cur.push(Span::new(format!(" ({url})"), Style::Dim));
                }
            }
            _ => {}
        }
    }

    /// The quote marks and list indent a code line starts with, then the faint edge.
    fn code_lead(&self) -> Vec<Span> {
        let mut spans = Vec::new();
        for _ in 0..self.quote {
            spans.push(Span::new("> ", Style::Dim));
        }
        // inside a list the edge lines up with the item's text
        if !self.lists.is_empty() {
            spans.push(Span::plain("  ".repeat(self.lists.len())));
        }
        spans.push(Span::new(EDGE, Style::Faint));
        spans
    }

    fn code_block(&mut self, info: &str, body: &str) {
        let lines = match Lang::from_info(info).map(|l| highlight::highlight(l, body)) {
            Some(lines) => lines,
            None => body
                .lines()
                .map(|l| {
                    if l.is_empty() {
                        Vec::new()
                    } else {
                        vec![Span::new(l, Style::CodeText)]
                    }
                })
                .collect(),
        };
        if let Some(header) = code_header_with_lead(info, self.width, self.code_lead()) {
            self.out.push(header);
        }
        for line in lines {
            let mut spans = self.code_lead();
            spans.extend(line);
            self.out.push(spans);
        }
    }

    fn finish(mut self) -> Vec<Vec<Span>> {
        self.end_line();
        while self.out.last().is_some_and(Vec::is_empty) {
            self.out.pop();
        }
        self.out
    }
}

pub fn code_line(line: Vec<Span>) -> Vec<Span> {
    let mut spans = vec![Span::new(EDGE, Style::Faint)];
    spans.extend(line);
    spans
}

pub fn code_header(info: &str, width: u16) -> Option<Vec<Span>> {
    code_header_with_lead(
        info,
        usize::from(width),
        vec![Span::new(EDGE, Style::Faint)],
    )
}

fn code_header_with_lead(info: &str, width: usize, mut spans: Vec<Span>) -> Option<Vec<Span>> {
    let (lang, file) = fence_info(info);
    if lang.is_empty() && file.is_none() {
        return None;
    }
    let lead: usize = spans.iter().map(|s| s.text.width()).sum();
    let file_width = file.as_deref().map_or(0, UnicodeWidthStr::width);
    if let Some(file) = file {
        spans.push(Span::new(file, Style::Path));
    }
    if !lang.is_empty() {
        let gap = width
            .saturating_sub(lead + file_width + lang.width())
            .max(if file_width > 0 { 2 } else { 0 });
        spans.push(Span::plain(" ".repeat(gap)));
        spans.push(Span::new(lang, Style::Dim));
    }
    Some(spans)
}
