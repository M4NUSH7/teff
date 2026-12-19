use super::LifecycleError;
use crate::engine::Shared;
use std::collections::HashMap;
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::Decoded;
use teff_gate::templates::{self, TemplateId, Vars};
use teff_provider::{Message, Part, Role};

pub struct StubCfg {
    pub after_turns: u32,
    pub min_len: usize,
}

impl Default for StubCfg {
    fn default() -> Self {
        Self {
            after_turns: 10,
            min_len: 1000,
        }
    }
}

// [SOT:ctx:stub-rule] Only long results older than the configured turn threshold are stale.
pub fn rule_stale(turn_age: u32, len: usize, cfg: &StubCfg) -> bool {
    turn_age > cfg.after_turns && len > cfg.min_len
}

/// The argument a stub names its call by.
pub(super) fn call_target(args: &serde_json::Value) -> String {
    ["path", "file", "command", "text"]
        .iter()
        .find_map(|key| args[*key].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| args.to_string())
}

/// The one-line replacement for a tool result stored as blob `sha`.
pub(super) fn stub_text(tool: &str, target: &str, content: &str, sha: &str) -> String {
    let first = content.lines().next().unwrap_or("").chars().take(120).collect::<String>();
    let target = target.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("[stub: {tool} {target} - {first}; full result: blob {sha}]")
}

pub(crate) async fn replace(
    shared: &Shared,
    history: &mut [Message],
    current_start: usize,
    task: &str,
) -> Result<usize, LifecycleError> {
    if !shared.harness.get().stubs {
        return Ok(0);
    }
    let cfg = StubCfg {
        after_turns: shared.settings.config.context.stub_after_turns,
        ..StubCfg::default()
    };
    let starts: Vec<_> = history
        .iter()
        .enumerate()
        .filter_map(|(i, message)| {
            (message.role == Role::User
                && !message.parts.iter().any(|p| matches!(p, Part::ToolResult { .. })))
            .then_some(i)
        })
        .collect();
    let current_turn = starts.partition_point(|i| *i <= current_start);
    let asker = shared.get::<Asker>().filter(|asker| asker.has_model_tier());
    let mut calls = HashMap::new();
    for part in history.iter().flat_map(|m| &m.parts) {
        if let Part::ToolCall { id, name, args } = part {
            calls.insert(id.clone(), (name.clone(), call_target(args)));
        }
    }
    let mut count = 0;
    for (i, message) in history[..current_start].iter_mut().enumerate() {
        for part in &mut message.parts {
            let Part::ToolResult { id, content, .. } = part else {
                continue;
            };
            if content.len() <= cfg.min_len || content.starts_with("[stub:") {
                continue;
            }
            let Some((tool, target)) = calls.get(id) else {
                continue;
            };
            let turn_age = current_turn.saturating_sub(starts.partition_point(|start| *start <= i));
            let stale = rule_stale(u32::try_from(turn_age).unwrap_or(u32::MAX), content.len(), &cfg);
            let decoded = if let Some(asker) = asker.clone() {
                let rendered = templates::render(
                    TemplateId::StaleResult,
                    &Vars::new(asker.counter())
                        .set("task", task)
                        .set("tool", tool.as_str())
                        .set("target", target.as_str())
                        .set("content", content.chars().take(300).collect::<String>()),
                );
                let (card, questions) = (rendered.card, rendered.questions);
                tokio::task::spawn_blocking(move || {
                    asker
                        .ask(Use::StaleResult, &card, &questions)
                        .first()
                        .map(|a| a.decoded)
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            let replace = match decoded {
                Some(Decoded::Noul(relevant)) => !relevant,
                _ => stale,
            };
            if !replace {
                continue;
            }
            let sha = teff_store::blobs::put(&shared.db, &shared.folder, content.as_bytes())?;
            *content = stub_text(tool, target, content, &sha);
            count += 1;
        }
    }
    Ok(count)
}
