//! The transcript of a resumed session, rebuilt from the project store as blocks.

#![allow(dead_code, reason = "the full-frame launcher calls the replay")]

use std::collections::HashMap;
use std::path::Path;

use teff_core::facts::codec;
use teff_provider::Part;

use super::block::{Block, Gutter, UserState};
use crate::transcript::{self, Line, LineKind, Span, Style};

/// The newest messages replayed; the older ones are summed up in one line.
const CAP: usize = 500;

// [SOT:tui:replay] the earlier conversation of a session as blocks: user messages, agent text and tool head lines
/// The blocks of `session`'s conversation in the store at `db_path`; `folder` is the project folder for image blobs.
pub fn load(db_path: &Path, session: &str, folder: &Path) -> Result<Vec<Block>, String> {
    let db = teff_store::Db::open(db_path).map_err(|e| e.to_string())?;
    let (messages, calls) = db
        .read(|c| {
            let messages = teff_store::rows::messages(c, session)?;
            let calls = teff_store::rows::tool_calls(c, session)?;
            Ok((messages, calls))
        })
        .map_err(|e| e.to_string())?;
    let status: HashMap<&str, &str> = calls
        .iter()
        .map(|c| (c.id.as_str(), c.status.as_str()))
        .collect();
    let mut blocks = Vec::new();
    let skipped = messages.len().saturating_sub(CAP);
    if skipped > 0 {
        blocks.push(note(format!("... {skipped} earlier messages not shown")));
    }
    let mut new_group = false;
    for m in &messages[skipped..] {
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
                if text.is_empty() {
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
                            let line = Line::new(
                                LineKind::Status,
                                transcript::tool_head(
                                    "\u{25cf}",
                                    dot(status.get(id.as_str()).copied()),
                                    "",
                                    &transcript::tool_name(&name),
                                    &target(&args),
                                ),
                            );
                            blocks.push(Block::Lines(vec![line]));
                        }
                        Part::Image(_) => blocks.push(note("[image]")),
                        Part::Thinking { .. } | Part::ToolResult { .. } => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(blocks)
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