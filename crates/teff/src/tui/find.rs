//! Search in the transcript: `ctrl+f` finds text in the store's rows and scrolls to it (43-05b).

#![allow(dead_code, reason = "the full-frame screen opens find and sends it keys")]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};

use super::block::Keyed;
use super::blocks::Store;
use super::scroll::ScrollState;

// [SOT:tui:find] the query and the current match; matches are the rows containing the query, recomputed at each call
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Find {
    pub query: String,
    pub at: usize,
    open: bool,
}

impl Find {
    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// While open every key is taken; none passes.
    pub fn on_key(&mut self, key: KeyEvent, store: &mut Store, width: u16, height: u16, scroll: &mut ScrollState) -> Keyed {
        if !self.open {
            return Keyed::Pass;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char(c) if !ctrl => {
                self.query.push(c);
                self.at = 0;
                self.show(store, width, height, scroll);
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.show(store, width, height, scroll);
            }
            KeyCode::Enter | KeyCode::Down | KeyCode::Up => {
                let hits = matches(store, width, &self.query);
                let n = hits.len();
                if n > 0 {
                    let at = self.at.min(n - 1);
                    self.at = if key.code == KeyCode::Up {
                        (at + n - 1) % n
                    } else {
                        (at + 1) % n
                    };
                    self.go_to(&hits, store, width, height, scroll);
                }
            }
            KeyCode::Esc => self.close(),
            _ => {}
        }
        Keyed::Taken
    }

    /// The footer row: `find: {query}`, then `{n}/{count}` and `esc close` at the right.
    pub fn bar(&self, count: usize, width: u16) -> RLine<'static> {
        let n = if count == 0 { 0 } else { (self.at + 1).min(count) };
        let left = format!("find: {}", self.query);
        let right = format!("{n}/{count}  esc close");
        RLine::from(RSpan::raw(fit(&left, &right, width)))
    }

    /// Recomputes the matches and pins the window to the current one.
    fn show(&mut self, store: &mut Store, width: u16, height: u16, scroll: &mut ScrollState) {
        let hits = matches(store, width, &self.query);
        if hits.is_empty() {
            self.at = 0;
            return;
        }
        self.at = self.at.min(hits.len() - 1);
        self.go_to(&hits, store, width, height, scroll);
    }

    /// Pins the window so the matching row sits on its third row; a match in the last screen follows the end.
    fn go_to(&self, hits: &[usize], store: &mut Store, width: u16, height: u16, scroll: &mut ScrollState) {
        let row = hits[self.at];
        let count = store.count(width);
        let last = count.saturating_sub(usize::from(height));
        let top = row.saturating_sub(2).min(last);
        if top == last {
            scroll.top = None;
            return;
        }
        let block = store.block_of_row(width, top).unwrap_or(0);
        scroll.top = Some((block, top - store.row_of_block(width, block)));
    }
}

/// Adds `REVERSED` to the characters of each row that match `query` (ASCII case-insensitive), keeping the other styles.
pub fn highlight(rows: &mut [RLine<'static>], query: &str) {
    if query.is_empty() {
        return;
    }
    let needle: Vec<char> = query.chars().map(|c| c.to_ascii_lowercase()).collect();
    for row in rows.iter_mut() {
        let text: Vec<char> = row.spans.iter().flat_map(|s| s.content.chars()).collect();
        if needle.len() > text.len() {
            continue;
        }
        let lower: Vec<char> = text.iter().map(|c| c.to_ascii_lowercase()).collect();
        let mut marks = vec![false; text.len()];
        let mut hit = false;
        for start in 0..=text.len() - needle.len() {
            if lower[start..start + needle.len()] == needle[..] {
                marks[start..start + needle.len()].fill(true);
                hit = true;
            }
        }
        if !hit {
            continue;
        }
        let mut spans: Vec<RSpan<'static>> = Vec::new();
        let mut i = 0;
        for span in &row.spans {
            for c in span.content.chars() {
                let style = if marks[i] {
                    span.style.add_modifier(Modifier::REVERSED)
                } else {
                    span.style
                };
                match spans.last_mut() {
                    Some(last) if last.style == style => last.content.to_mut().push(c),
                    _ => spans.push(RSpan::styled(c.to_string(), style)),
                }
                i += 1;
            }
        }
        row.spans = spans;
    }
}

/// The rows of `store` that contain `query`, one per row, in order.
fn matches(store: &mut Store, width: u16, query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    let needle = query.to_ascii_lowercase();
    store
        .plain(width)
        .into_iter()
        .enumerate()
        .filter(|(_, row)| row.to_ascii_lowercase().contains(&needle))
        .map(|(i, _)| i)
        .collect()
}

fn width_of(text: &str) -> usize {
    RSpan::raw(text).width()
}

/// `left`, the gap and `right` when both fit `width`, cut to it otherwise.
fn fit(left: &str, right: &str, width: u16) -> String {
    let w = usize::from(width);
    let used = width_of(left) + width_of(right);
    if used <= w {
        format!("{left}{}{right}", " ".repeat(w - used))
    } else {
        cut(&format!("{left} {right}"), width)
    }
}

/// The leading characters of `text` that fit in `width` columns.
fn cut(text: &str, width: u16) -> String {
    let max = usize::from(width);
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += width_of(&c.to_string());
            used <= max
        })
        .collect()
}