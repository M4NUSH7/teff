//! Recovery from a context-too-long reply: one rebuild from the log with a harder cut, then a pause.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use teff_provider::fallback::ModelKey;

use crate::context::Context;
use crate::engine::{Shared, TurnIo};
use crate::facts::{Fact, FactKind};
use crate::kernel::types::{KernelState, PauseReason};
use crate::kernel::window::{self, WindowStore};
use crate::lifecycle::{Cut, rebuild_history};
use crate::protocol::{Event, Role, SessionId};

/// What the call site does after an overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    Retry,
    Pause,
}

/// What `on_overflow` needs; the context is the agent's own.
pub struct RecoverCx<'a> {
    pub shared: &'a Arc<Shared>,
    pub context: &'a mut Context,
    pub session: &'a SessionId,
    pub io: &'a TurnIo,
    pub turn: u32,
    pub key: &'a ModelKey,
    /// The token estimate of the request that overflowed.
    pub sent_tokens: u64,
}

/// The overflow count of the current episode; an agent holds one.
// [SOT:kernel:recover] One recovery per overflow episode: a hard rebuild, then a pause.
#[derive(Debug, Default)]
pub struct Recover {
    pub attempts: u32,
}

impl Recover {
    /// The first overflow since the last success rebuilds the history and retries; the second pauses.
    pub async fn on_overflow(&mut self, cx: RecoverCx<'_>) -> Recovery {
        if self.attempts > 0 {
            return Self::pause(&cx).await;
        }
        if let Some(cache) = cache_dir(cx.shared) {
            let _ = WindowStore::open(&cache).0.learn_overflow(cx.key, cx.sent_tokens);
        }
        let Ok(history) = rebuild_history(&cx.shared.db, cx.session, &Cut::hard()) else {
            return Self::pause(&cx).await;
        };
        let cap = fit_window(&cx);
        let mut estimate = cx.context.clone();
        estimate.replace_history(history.clone());
        let tokens: u64 = estimate.breakdown().rows.iter().map(|(_, n)| n).sum();
        let after = if cap == 0 { 0.0 } else { tokens as f64 / cap as f64 };
        if after >= cx.shared.settings.config.context.compact_hard {
            return Self::pause(&cx).await;
        }
        cx.context.replace_history(history);
        self.attempts += 1;
        let mut fact = Fact::new(FactKind::Turn);
        fact.detail = Some(json!({"recovery":{"cut":"hard","attempt":self.attempts}}));
        cx.shared.facts.record(cx.session, cx.turn, fact);
        cx.io
            .emit(Event::Status {
                role: Role::Utility,
                task: None,
                verb: "recovering".into(),
                target: "context too long".into(),
                reason: None,
            })
            .await;
        Recovery::Retry
    }

    /// A reply arrived: the next overflow starts a new episode.
    pub fn on_success(&mut self) {
        self.attempts = 0;
    }

    /// Persists the pause, tells the front end, and asks the call site to end the run.
    async fn pause(cx: &RecoverCx<'_>) -> Recovery {
        let _ = KernelState::mark_paused(&cx.shared.db, &cx.session.0, PauseReason::ContextTooLong);
        cx.io
            .emit(Event::Paused {
                reason: "context too long after one recovery".into(),
                until: None,
            })
            .await;
        Recovery::Pause
    }
}

/// The window of the model that overflowed, which the rebuilt history is measured against.
fn fit_window(cx: &RecoverCx<'_>) -> u64 {
    let context = cx.shared.models.choices().iter().find(|choice| choice.key == *cx.key).map_or(0, |choice| choice.context);
    window::effective_for_context(cx.shared, cx.key, context)
}

/// The cache folder `windows.json` lives in.
fn cache_dir(shared: &Shared) -> Option<PathBuf> {
    shared.folder.parent().and_then(Path::parent).map(|home| crate::config::TeffHome::at(home).cache())
}