//! The transcript of a resumed session, rebuilt from the project store as blocks.

#![allow(dead_code, reason = "the full-frame launcher calls the replay")]

use std::collections::{HashMap, HashSet};
use std::path::Path;

use teff_core::facts::codec;
use teff_provider::Part;
use teff_store::rows::ToolCall;

use super::block::{Block, Gutter, UserState};
use crate::transcript::{self, Line, LineKind, Span, Style};

/// The newest blocks replayed; the older messages are summed up in one line.
const CAP: usize = 500;

// [SOT:tui:replay] the earlier conversation of a session as blocks: user messages, agent text and tool head lines
/// The blocks of `session`'s conversation in the store at `db_path`; `folder` is the project folder for image blobs.
pub fn load(db_path: &Path, session: &str, folder: &Path) -> Result<Vec<Block>, String> {
    let db = teff_store::Db::open(db_path).map_err(store_note)?;
    let (messages, calls, harness) = db
        .read(|c| {
            let messages = teff_store::rows::messages(c, session)?;
            let calls = teff_store::rows::tool_calls(c, session)?;
            let harness = teff_store::rows::harness_messages(c, session)?;
            Ok((messages, calls, harness))
        })
        .map_err(store_note)?;
    let harness: HashSet<String> = harness.into_iter().collect();
    let stored: HashMap<&str, &ToolCall> = calls.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut blocks = Vec::new();
    // messages left out before any block was built, and where each built message starts in `blocks`
    let skipped = messages.len().saturating_sub(CAP);
    let mut starts = Vec::new();
    let mut new_group = false;
    for m in &messages[skipped..] {
        if harness.contains(&m.id) {
            continue;
        }
        starts.push(blocks.len());
        let parts = match m.blocks.as_deref() {
            Some(json) => match codec::from_blocks(json, folder) {
                Ok(parts) => parts,
                // a user row with its text intact is shown from that text
                Err(_) if m.role == "user" && m.content.as_deref().is_some_and(|t| !t.is_empty()) => Vec::new(),
                Err(_) => {
                    blocks.push(note(format!("[message {} could not be read]", m.id)));
                    continue;
                }
            },
            None => Vec::new(),
        };
        match m.role.as_str() {
            "user" => {
                let text = user_text(m.content.as_deref(), &parts);
                if text.is_empty() || looks_harness(&text) {
                    continue;
                }
                // the same block as a message of this session
                gap(&mut blocks);
                blocks.push(Block::User { text, agent: None, state: UserState::Sent });
                gap(&mut blocks);
                new_group = true;
            }
            "assistant" => {
                for part in parts {
                    match part {
                        Part::Text(text) => {
                            let gutter = if new_group {
                                new_group = false;
                                gap(&mut blocks);
                                Gutter::Orb
                            } else {
                                Gutter::Blank
                            };
                            blocks.push(Block::Markdown {
                                src: text,
                                kind: LineKind::Finding,
                                gutter,
                            });
                        }
                        Part::ToolCall { id, name, args } => {
                            let call = stored.get(id.as_str()).copied();
                            let mut head = transcript::tool_head(
                                "\u{25cf}",
                                dot(call.map(|c| c.status.as_str())),
                                "",
                                &transcript::tool_name(&name),
                                &target(&args),
                            );
                            head.extend(outcome(call));
                            blocks.push(Block::Lines(vec![Line::new(LineKind::Status, head)]));
                        }
                        Part::Image(_) => blocks.push(note("[image]")),
                        Part::Thinking { .. } | Part::ToolResult { .. } => {}
                    }
                }
            }
            _ => {}
        }
    }
    // at most CAP blocks, cut between messages; one row says how many older messages are left out
    let mut left = skipped;
    if blocks.len() > CAP {
        let (cut, dropped) = match starts.iter().position(|start| blocks.len() - start <= CAP) {
            Some(at) => (starts[at], at),
            None => (blocks.len() - CAP, starts.len()),
        };
        blocks.drain(..cut);
        left += dropped;
    }
    if left > 0 {
        blocks.insert(0, note(format!("{left} older messages are not drawn")));
    }
    Ok(blocks)
}

fn store_note(error: teff_store::StoreError) -> String {
    let text = error.to_string();
    let rest = text.strip_prefix("teff-store: ").unwrap_or(&text);
    let why = rest.strip_prefix("sqlite: ").unwrap_or(rest);
    teff_core::trouble::build("The session could not be saved", why, "/handoff keeps your work; then start again")
}

/// A harness prompt stored before the origin flag existed: the plan nudge and a gate refusal.
fn looks_harness(text: &str) -> bool {
    text.starts_with("call the plan tool now with {\"summary\": \"<what changes and where")
        || text.starts_with("missing past_failure:")
        || text.starts_with("investigate exactly these items, then call the plan tool again")
        || text.starts_with("re-plan; treat as constraints:")
        || text.starts_with("planning is skipped for this turn;")
}

/// What the stored call adds to its head line: the counts of a change, the reason of a failure.
fn outcome(call: Option<&ToolCall>) -> Vec<Span> {
    let Some(call) = call else { return Vec::new() };
    let output = call.output.as_deref().unwrap_or_default();
    let mut spans = Vec::new();
    if let Some((added, removed)) = counts_in(output) {
        spans.push(Span::plain(" "));
        spans.push(Span::new(format!("+{added}"), Style::Ok));
        spans.push(Span::plain(" "));
        spans.push(Span::new(format!("\u{2212}{removed}"), Style::Err));
    }
    let reason = output.lines().map(str::trim).find(|l| !l.is_empty());
    if let Some(reason) = reason.filter(|_| call.status == "failed") {
        spans.push(Span::new(format!(" {reason}"), Style::Err));
    }
    spans
}

/// The `+a -r` of the stored summary form `(+a -r lines)`; any other `+N -M` in an output gives none.
pub(super) fn counts_in(output: &str) -> Option<(usize, usize)> {
    output.match_indices("(+").find_map(|(at, _)| {
        let (added, rest) = number(&output[at + 2..])?;
        let rest = rest.strip_prefix(' ')?;
        let rest = rest.strip_prefix('-').or_else(|| rest.strip_prefix('\u{2212}'))?;
        let (removed, rest) = number(rest)?;
        rest.starts_with(" lines)").then_some((added, removed))
    })
}

/// The number the text starts with and what follows it.
fn number(text: &str) -> Option<(usize, &str)> {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let value = text[..end].parse().ok()?;
    Some((value, &text[end..]))
}

/// The prompt of a user message: its content, or the text parts of its blocks.
fn user_text(content: Option<&str>, parts: &[Part]) -> String {
    if let Some(text) = content.filter(|t| !t.is_empty()) {
        return text.to_owned();
    }
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

/// The path, command or query a tool call shows in its head line.
fn target(args: &serde_json::Value) -> String {
    ["path", "command", "pattern", "query", "url"]
        .iter()
        .find_map(|key| args.get(key).and_then(serde_json::Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

/// The colour of a tool head's dot: the stored status, `ok` when there is none.
fn dot(status: Option<&str>) -> Style {
    match status {
        None | Some("ok") => Style::Ok,
        Some("denied" | "cancelled") => Style::Warn,
        Some(_) => Style::Err,
    }
}

/// The faint row between a resumed conversation and what is new: `resumed, 14:32`.
pub fn resumed() -> Block {
    let now = teff_core::when::now_ms();
    let clock = teff_core::when::clock(now, teff_core::when::offset_at(now));
    Block::Lines(vec![Line::new(LineKind::Status, vec![Span::new(format!("resumed, {clock}"), Style::Faint)])])
}

/// One dim line as its own block.
pub(crate) fn note(text: impl Into<String>) -> Block {
    Block::Lines(vec![Line::new(
        LineKind::Status,
        vec![Span::new(text, Style::Dim)],
    )])
}

/// One empty line between two blocks, never two and never at the top: the spacing of a running conversation.
fn gap(blocks: &mut Vec<Block>) {
    let spaced = match blocks.last() {
        Some(Block::Lines(lines)) => lines.last().is_some_and(|l| l.spans.iter().all(|s| s.text.trim().is_empty())),
        Some(_) => false,
        None => true,
    };
    if !spaced {
        blocks.push(Block::Lines(vec![blank()]));
    }
}

/// An empty line.
fn blank() -> Line {
    Line::new(LineKind::Status, Vec::new())
}