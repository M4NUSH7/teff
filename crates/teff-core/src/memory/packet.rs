//! The packet: the records an answer is built from and the text the lead model reads (47-10).

use chrono::NaiveDate;

use super::ask::{Coverage, Packet, PacketItem};
use crate::links::{Rec, header};

/// The last line of every rendered packet.
const CLOSING: &str = "Answer only from these records and cite their ids; if they do not answer the question, say so and do not guess.";

/// The packet's target size in tokens; a larger budget does not raise it.
const TARGET_TOKENS: usize = 1500;

/// The token estimate of the budget.
const CHARS_PER_TOKEN: usize = 4;

/// A packet of `items` ordered newest first; `no_record` is set when there are none.
pub fn build(mut items: Vec<PacketItem>, coverage: Coverage) -> Packet {
    items.sort_by(|a, b| b.date.cmp(&a.date));
    let no_record = items.is_empty();
    Packet { items, coverage, no_record }
}

/// The header line of one record and its quoted lines.
fn block(item: &PacketItem) -> String {
    let at = NaiveDate::parse_from_str(&item.date, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp_millis());
    let rec = Rec {
        id: item.id.clone(),
        kind: item.kind.clone(),
        at,
        summary: item.lines.first().cloned().unwrap_or_default(),
        links: Vec::new(),
        stale: false,
    };
    let mut out = header(&rec);
    for line in &item.lines {
        out.push_str("\n> ");
        out.push_str(line);
    }
    out
}

fn omitted_line(n: usize) -> String {
    format!("+{n} more records omitted; open an id for the rest")
}

impl Packet {
    // [SOT:mem:packet] Header, one line and its quotes per record, the omitted count, then the closing instruction.
    pub fn render(&self, budget_tokens: usize) -> String {
        self.render_marked(budget_tokens, false)
    }

    /// `render`, with the coverage line naming an exhaustive read.
    pub(super) fn render_marked(&self, budget_tokens: usize, exhaustive: bool) -> String {
        let Coverage { searched, candidates, passed } = self.coverage;
        let mark = if exhaustive { ", exhaustive" } else { "" };
        if self.items.is_empty() {
            return format!("no record\nSearched {searched} cards, {candidates} candidates, {passed} passed{mark}.\n{CLOSING}");
        }
        let budget = budget_tokens.min(TARGET_TOKENS);
        let header = format!("Memory records (searched {searched}, candidates {candidates}, passed {passed}{mark}):");
        let blocks: Vec<String> = self.items.iter().map(block).collect();
        // Every part but the last is followed by one newline.
        let fixed = header.chars().count() + 1 + CLOSING.chars().count();
        let mut used: usize = blocks.iter().map(|b| b.chars().count() + 1).sum();
        let mut kept = blocks.len();
        while kept > 0 {
            let omitted = blocks.len() - kept;
            let note = if omitted == 0 { 0 } else { omitted_line(omitted).chars().count() + 1 };
            if (fixed + used + note) / CHARS_PER_TOKEN <= budget {
                break;
            }
            kept -= 1;
            used -= blocks[kept].chars().count() + 1;
        }
        let mut parts: Vec<String> = vec![header];
        parts.extend(blocks.iter().take(kept).cloned());
        if kept < blocks.len() {
            parts.push(omitted_line(blocks.len() - kept));
        }
        parts.push(CLOSING.to_string());
        parts.join("\n")
    }
}
