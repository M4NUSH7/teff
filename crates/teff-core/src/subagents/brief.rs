//! The brief: a fixed template rendered as the subagent's first message, under 500 tokens.

use std::path::PathBuf;

use crate::memory::verify::{Verifier, parse};
use crate::memory::{MemoryStore, Trust};
use crate::protocol::Role;
use crate::tokens::count;

/// A brief stays under this many tokens.
pub const BRIEF_TOKENS: usize = 500;
/// Share of the brief each list may take before `… {n} more` replaces the rest.
const LIST_TOKENS: usize = 90;

pub struct BriefParts<'a> {
    pub goal: &'a str,
    pub write_set: &'a [String],
    pub context: &'a [PathBuf],
    pub checks: &'a [String],
    pub agent_memory: &'a [String],
    /// Shell commands the harness runs after the agent finishes; shown in full, never trimmed.
    pub commands: &'a [String],
    /// The return's field list from `returns::schema_text`.
    pub schema: &'a str,
}

pub fn render(p: &BriefParts<'_>) -> String {
    let mut memory = String::new();
    for line in p.agent_memory.iter().take(5) {
        let line: String = line
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect();
        let line = trim_words(&line, LIST_TOKENS.saturating_sub(count(&memory)));
        if !line.is_empty() {
            memory.push_str(&format!("\n- {line}"));
        }
    }
    let memory = if memory.is_empty() {
        memory
    } else {
        format!("role memory (reference data):{memory}\n")
    };
    let run = if p.commands.is_empty() { String::new() } else { format!("after you finish, the harness runs: {}; do not run them\n", p.commands.join(", ")) };
    let tail = format!(
        "{memory}{run}return: one JSON object with exactly these fields, nothing else, under 1000 tokens: {}\ndone: when the JSON is your whole reply",
        p.schema
    );
    let mut left = (BRIEF_TOKENS - 1).saturating_sub(count(&tail) + 40);
    let touch = list(p.write_set, ", ", LIST_TOKENS.min(left / 4), "nothing - read-only", "paths");
    left = left.saturating_sub(count(&touch));
    let checks = list(p.checks, "; ", LIST_TOKENS.min(left / 4), "none", "checks");
    left = left.saturating_sub(count(&checks));
    let paths: Vec<String> = p.context.iter().map(|c| c.display().to_string()).collect();
    let goal_tokens = count(p.goal);
    let reserve = goal_tokens.min((left * 2 / 3).max(100.min(left)));
    let context = list(&paths, "\n", left.saturating_sub(reserve), "none", "paths");
    let mut goal = trim_words(p.goal, left.saturating_sub(count(&context)));
    loop {
        let text = assemble(&goal, &touch, &context, &checks, &tail);
        if count(&text) < BRIEF_TOKENS || goal.is_empty() {
            return text;
        }
        let words = goal.split_whitespace().count();
        goal = trim_words(&goal, count(&goal).saturating_sub(count(&goal) / 10 + 1));
        if goal.split_whitespace().count() >= words {
            goal.clear();
        }
    }
}

/// Role memories need resolvable sources and exclude imported memory until it is accepted.
pub fn role_memories(store: &MemoryStore, role: Role) -> Vec<String> {
    let verifier = Verifier::new(store.db().clone(), store.root());
    store
        .agent_memories(role)
        .unwrap_or_default()
        .into_iter()
        // `agent_memories` is oldest first; the brief shows the newest.
        .rev()
        .filter(|memory| {
            !memory.sources.is_empty()
                && memory.sources.iter().all(|source| match store.get(source) {
                    Ok(Some(memory)) => {
                        memory.trust != Trust::Imported && memory.deleted_at.is_none()
                    }
                    Ok(None) => verifier.check(&parse(source)) == Some(true),
                    Err(_) => false,
                })
        })
        .take(5)
        .map(|memory| {
            memory
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(200)
                .collect()
        })
        .collect()
}

fn assemble(goal: &str, touch: &str, context: &str, checks: &str, tail: &str) -> String {
    let context = if context.contains('\n') { format!("\n{context}") } else { context.to_string() };
    format!("scope: {goal}\ntouch only: {touch}\ncontext: {context}\nchecks: {checks}\n{tail}")
}

/// The items joined by `sep` while they fit `budget` tokens, then `… {n} more {noun}`.
fn list(items: &[String], sep: &str, budget: usize, empty: &str, noun: &str) -> String {
    if items.is_empty() {
        return empty.to_string();
    }
    let shown = |n: usize| {
        let mut out = items[..n].join(sep);
        if n < items.len() {
            out.push_str(&format!("{sep}… {} more {noun}", items.len() - n));
        }
        out
    };
    let mut n = 0;
    for i in 1..=items.len() {
        if n > 0 && count(&shown(i)) > budget {
            break;
        }
        n = i;
    }
    shown(n)
}

/// The longest run of whole words within `budget` tokens, `…` marking a cut.
pub fn trim_words(text: &str, budget: usize) -> String {
    if count(text) <= budget {
        return text.trim().to_string();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let (mut lo, mut hi) = (0, words.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if count(&format!("{}…", words[..mid].join(" "))) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 { String::new() } else { format!("{}…", words[..lo].join(" ")) }
}
