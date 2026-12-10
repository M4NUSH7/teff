//! The context report uses actual provider usage, with local estimates for its categories.
use super::{Command, CommandSpec};
use crate::engine::CommandCx;
use crate::protocol::{ContextCategory, ContextReport, ContextRow, Event, Role};
use futures_util::future::BoxFuture;

pub struct ContextCommand {
    spec: CommandSpec,
}

impl Default for ContextCommand {
    fn default() -> Self {
        Self {
            spec: CommandSpec::new("context", "what fills the context window", "/context"),
        }
    }
}

impl Command for ContextCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let breakdown = cx.agent().context().breakdown();
            let last = cx.agent().last_call().cloned();
            let key = last
                .as_ref()
                .map(|call| call.model.clone())
                .or_else(|| cx.models().current(Role::Orchestrator));
            let window = last.as_ref().map(|call| call.window).unwrap_or_else(|| {
                cx.models()
                    .choices()
                    .iter()
                    .find(|entry| Some(&entry.key) == key.as_ref())
                    .map_or(0, |entry| entry.context)
            });
            let sum: u64 = breakdown.rows.iter().map(|(_, tokens)| *tokens).sum();
            let used = last.as_ref().map_or(sum, |call| {
                call.usage.input + call.usage.cache_read + call.usage.cache_write
            });
            let instructions = &cx.settings().instructions;
            let mut files: Vec<_> = [&instructions.global, &instructions.project]
                .into_iter()
                .flatten()
                .filter_map(|file| file.path.file_name())
                .map(|file| file.to_string_lossy().into_owned())
                .collect();
            files.dedup();
            let mut rows: Vec<_> = breakdown
                .rows
                .into_iter()
                .map(|(category, tokens)| ContextRow {
                    category,
                    tokens: if sum == 0 {
                        0
                    } else {
                        (u128::from(tokens) * u128::from(used) / u128::from(sum)) as u64
                    },
                    note: match category {
                        ContextCategory::Instructions if !files.is_empty() => {
                            Some(files.join(", "))
                        }
                        ContextCategory::ToolResults if breakdown.stubs > 0 => {
                            Some(format!("{} stubbed", breakdown.stubs))
                        }
                        _ => None,
                    },
                })
                .collect();
            let allocated: u64 = rows.iter().map(|row| row.tokens).sum();
            rows.iter_mut()
                .find(|row| row.category == ContextCategory::Messages)
                .expect("seven categories")
                .tokens += used - allocated;
            let report = ContextReport {
                model: key
                    .map_or_else(String::new, |key| format!("{}/{}", key.provider, key.model)),
                window,
                used,
                rows,
                cached_prefix: last.as_ref().map_or(0, |call| call.usage.cache_read),
                prefix: breakdown.prefix,
                compact_at: cx.settings().config.context.compact_at as f32,
            };
            let _ = cx.events().send(Event::ContextReport { report }).await;
            let db = cx.db().clone();
            if let Ok(text) = tokio::task::spawn_blocking(move || crate::index::status_line(&db)).await {
                let _ = cx.events().send(Event::StatusNote { key: "index".into(), text }).await;
            }
        })
    }
}
