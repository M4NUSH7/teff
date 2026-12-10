//! The blocking ask, its deadline and default, `changed` and `sweep`.

use std::time::Duration;

use teff_store::now_ms;
use tokio::sync::watch;

use super::{Mailbox, Message, NewMessage, PostError, Reply, default_for, store};
use crate::protocol::{DecidedBy, Decision, MessageStatus};

impl Mailbox {
    // [SOT:mail:ask] Posts a blocking message and waits for an answer, the deadline's default, or cancel.
    pub async fn ask(
        &self,
        mut new: NewMessage,
        default: (Decision, String),
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Reply, PostError> {
        new.blocking = true;
        let session = new.session.clone();
        // Read before the post: the post wakes a responder's early return, which drops its guard.
        let at_once = self.inner.cfg.message_timeout_s == 0 || !self.has_responder(&session);
        let id = self.off(move |mb| mb.post(new)).await?;
        let mut cancel_live = true;
        loop {
            // The permit is taken before the state is read, so a change in between wakes the wait.
            let changed = self.inner.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let message = self.off(move |mb| Ok(mb.get(id))).await?.ok_or_else(|| PostError::Store("the message vanished".into()))?;
            if let Some(reply) = settled(&message, &default) {
                return Ok(reply);
            }
            let cancelled = *cancel.borrow_and_update();
            if cancelled {
                if self.off(move |mb| mb.cancel_one(id)).await? {
                    return Ok(Reply::Cancelled);
                }
                continue;
            }
            let now = now_ms();
            let due = message.due_ms.unwrap_or(now);
            if at_once || now >= due {
                let (decision, text) = default.clone();
                if self.off(move |mb| mb.settle(id, Some(decision), Some(text))).await? {
                    return Ok(Reply::Defaulted { decision: default.0, text: default.1 });
                }
                continue;
            }
            tokio::select! {
                _ = &mut changed => {}
                _ = tokio::time::sleep(Duration::from_millis((due - now).unsigned_abs())) => {}
                res = cancel.changed(), if cancel_live => cancel_live = res.is_ok(),
            }
        }
    }

    /// Completes when a message is posted or changes state.
    pub async fn changed(&self) {
        self.inner.changed.notified().await;
    }

    /// Expires every open blocking message past its deadline with the default of its kind.
    pub fn sweep(&self) -> usize {
        let due = store::select(
            &self.inner.db,
            "WHERE status = 'open' AND blocking = 1 AND due_ms IS NOT NULL AND due_ms <= ?1 ORDER BY id ASC",
            vec![rusqlite::types::Value::Integer(now_ms())],
        )
        .unwrap_or_default();
        let mut expired = 0;
        for message in due {
            let (decision, text) = default_for(message.kind).unzip();
            if self.settle(message.id, decision, text.map(String::from)).unwrap_or(false) {
                expired += 1;
            }
        }
        expired
    }

    /// Runs a store call off the async threads.
    async fn off<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Mailbox) -> Result<T, PostError> + Send + 'static,
    ) -> Result<T, PostError> {
        let mailbox = self.clone();
        tokio::task::spawn_blocking(move || f(&mailbox))
            .await
            .map_err(|e| PostError::Store(e.to_string()))?
    }
}

/// The reply a settled row stands for; `None` while it is open.
fn settled(message: &Message, default: &(Decision, String)) -> Option<Reply> {
    match message.status {
        MessageStatus::Open => None,
        MessageStatus::Answered => Some(Reply::Answered {
            decision: message.decision.unwrap_or(Decision::Answer),
            text: message.answer.clone().unwrap_or_default(),
            by: message.decided_by.unwrap_or(DecidedBy::Orchestrator),
        }),
        MessageStatus::Expired => Some(Reply::Defaulted {
            decision: message.decision.unwrap_or(default.0),
            text: message.answer.clone().unwrap_or_else(|| default.1.clone()),
        }),
        MessageStatus::Cancelled => Some(Reply::Cancelled),
    }
}
