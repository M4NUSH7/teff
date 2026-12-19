//! The context report uses actual provider usage, with local estimates for its categories.
use super::registry::Registry;
use super::{Command, CommandSpec};
use crate::engine::{CommandCx, Commands};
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

/// The context report of the session in use: the seven categories with their tokens.
pub(super) fn report(cx: &mut CommandCx<'_>) -> ContextReport {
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
    ContextReport {
        model: key
            .map_or_else(String::new, |key| format!("{}/{}", key.provider, key.model)),
        window,
        used,
        rows,
        cached_prefix: last.as_ref().map_or(0, |call| call.usage.cache_read),
        prefix: breakdown.prefix,
        compact_at: cx.settings().config.context.compact_at as f32,
    }
}

/// What this session spent and the limit of a run, read from the calls it recorded; `None` when the store cannot say.
pub(super) fn spend(cx: &CommandCx<'_>) -> Option<(f64, Option<f64>)> {
    let state = crate::lifecycle::budget::state(cx.db(), cx.session(), cx.settings()).ok()?;
    Some((state.spent_usd, state.limit_usd))
}

impl Command for ContextCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // In the full screen the stats view shows the context as its first section.
            if cx.screens()
                && let Some(registry) = cx.get::<Registry>()
                && registry.find("stats").is_some()
            {
                registry.run("stats", args.trim(), cx).await;
                return;
            }
            let report = report(cx);
            let _ = cx.events().send(Event::ContextReport { report }).await;
            let paths = teff_store::StorePaths::at(cx.folder().to_path_buf());
            if let Ok(text) = tokio::task::spawn_blocking(move || match crate::index::open_code(&paths) {
                Ok(store) => crate::index::status_line(&store.db),
                Err(_) => "index: not built".into(),
            })
            .await
            {
                let _ = cx.events().send(Event::StatusNote { key: "index".into(), text }).await;
            }
        })
    }
}
