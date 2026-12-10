//! Append-only parsing. Queries cover only text that has not entered scrollback.
use super::{grammars, lexer, push};
use crate::transcript::{Lang, Span, Style};
use std::cmp::Reverse;
use tree_sitter::{InputEdit, Parser, Point, QueryCursor, StreamingIterator, Tree};

pub struct Stream {
    lang: Lang,
    source: String,
    parser: Parser,
    tree: Option<Tree>,
    emitted: usize,
    point: Point,
    lexer: lexer::LexState,
    fallback: bool,
    open: Vec<Span>,
    #[cfg(test)]
    pub reused: usize,
    #[cfg(test)]
    pub queried_from: usize,
    #[cfg(test)]
    fail_next_parse: bool,
}

impl Stream {
    pub fn new(lang: Lang) -> Self {
        Self::with_grammar(lang, grammars::get(lang))
    }

    fn with_grammar(lang: Lang, grammar: Option<&grammars::Grammar>) -> Self {
        let mut parser = Parser::new();
        let fallback =
            grammar.is_none_or(|grammar| parser.set_language(&grammar.language).is_err());
        Self {
            lang,
            source: String::new(),
            parser,
            tree: None,
            emitted: 0,
            point: Point::new(0, 0),
            lexer: lexer::LexState::default(),
            fallback,
            open: Vec::new(),
            #[cfg(test)]
            reused: 0,
            #[cfg(test)]
            queried_from: 0,
            #[cfg(test)]
            fail_next_parse: false,
        }
    }

    #[cfg(test)]
    pub fn with_failed_query_for_test() -> Self {
        let grammar = grammars::compile(
            tree_sitter_rust::LANGUAGE.into(),
            "(invalid_language_node) @keyword",
        );
        assert!(grammar.is_none(), "the fixture query must fail to compile");
        Self::with_grammar(Lang::Rust, grammar.as_ref())
    }

    #[cfg(test)]
    pub fn fail_next_parse(&mut self) {
        self.fail_next_parse = true;
    }

    #[cfg(test)]
    pub fn using_fallback(&self) -> bool {
        self.fallback
    }

    /// Complete lines are returned once; parsing at line boundaries also makes whole-block
    /// rendering use precisely the same parse history as streaming.
    pub fn push(&mut self, delta: &str) -> Vec<Vec<Span>> {
        let mut out = Vec::new();
        for part in delta.split_inclusive('\n') {
            let old_len = self.source.len();
            let old_point = self.point;
            self.source.push_str(part);
            for byte in part.bytes() {
                if byte == b'\n' {
                    self.point.row += 1;
                    self.point.column = 0;
                } else {
                    self.point.column += 1;
                }
            }
            if !self.fallback {
                if let Some(tree) = &mut self.tree {
                    tree.edit(&InputEdit {
                        start_byte: old_len,
                        old_end_byte: old_len,
                        new_end_byte: self.source.len(),
                        start_position: old_point,
                        old_end_position: old_point,
                        new_end_position: self.point,
                    });
                    #[cfg(test)]
                    {
                        self.reused += 1;
                    }
                }
                self.tree = self.parser.parse(&self.source, self.tree.as_ref());
                #[cfg(test)]
                if std::mem::take(&mut self.fail_next_parse) {
                    self.tree = None;
                }
                self.fallback = self.tree.is_none();
            }
            let complete = part.ends_with('\n');
            let end = self.source.len() - usize::from(complete);
            let text = &self.source[self.emitted..end];
            let text = if complete {
                text.strip_suffix('\r').unwrap_or(text)
            } else {
                text
            };
            let spans = if self.fallback {
                let index = match self.lang {
                    Lang::Lexed(index) => index,
                    _ => lexer::GENERIC,
                };
                let def = lexer::TABLE
                    .get(usize::from(index))
                    .unwrap_or(&lexer::TABLE[usize::from(lexer::GENERIC)]);
                if complete {
                    lexer::line(def, &mut self.lexer, text)
                } else {
                    lexer::line(def, &mut self.lexer.clone(), text)
                }
            } else {
                #[cfg(test)]
                {
                    self.queried_from = self.emitted;
                }
                colour(
                    grammars::get(self.lang).expect("loaded grammar"),
                    self.tree.as_ref().expect("parsed tree"),
                    &self.source,
                    self.emitted,
                    self.emitted + text.len(),
                    self.lang,
                )
            };
            if complete {
                out.push(spans);
                self.emitted = self.source.len();
                self.open.clear();
            } else {
                self.open = spans;
            }
        }
        out
    }

    pub fn open(&self) -> Vec<Span> {
        self.open.clone()
    }

    pub fn finish(self) -> Option<Vec<Span>> {
        (self.source.len() > self.emitted).then_some(self.open)
    }
}

pub fn highlight(lang: Lang, source: &str) -> Vec<Vec<Span>> {
    let mut stream = Stream::new(lang);
    let mut lines = stream.push(source);
    if let Some(line) = stream.finish() {
        lines.push(line);
    }
    lines
}

pub(crate) fn colour(
    grammar: &grammars::Grammar,
    tree: &Tree,
    source: &str,
    start: usize,
    end: usize,
    lang: Lang,
) -> Vec<Span> {
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(start..source.len());
    let mut captures = cursor.captures(&grammar.query, tree.root_node(), source.as_bytes());
    let mut ranges = Vec::new();
    while let Some((matched, index)) = captures.next() {
        let capture = matched.captures()[*index];
        if grammar.query.capture_names()[capture.index as usize].starts_with("local.") {
            continue;
        }
        ranges.push((
            capture.node.start_byte(),
            capture.node.end_byte(),
            matched.pattern_index,
            grammar.tokens[capture.index as usize],
        ));
    }
    ranges.sort_by_key(|&(from, to, pattern, _)| (from, Reverse(to - from), pattern));
    ranges.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
    let base = Style::Code(Some(lang));
    let mut styles = vec![base; end - start];
    for (from, to, _, tok) in ranges {
        let from = from.max(start).min(end) - start;
        let to = to.max(start).min(end) - start;
        styles[from..to].fill(tok.map_or(base, Style::Tok));
    }
    let mut spans = Vec::new();
    for (offset, ch) in source[start..end].char_indices() {
        push(
            &mut spans,
            &source[start + offset..start + offset + ch.len_utf8()],
            styles[offset],
        );
    }
    spans
}
