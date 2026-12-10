//! The open-message digest at the start of an orchestrator turn.

use std::collections::HashSet;
use std::sync::Mutex;

use futures_util::future::BoxFuture;

use super::wait::listing;
use crate::config::AgentsCfg;
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::mailbox::Mailbox;
use crate::protocol::{MessageKind, MessageStatus, Role};

/// How far back the digest looks for messages that ended without an answer.
const LOOKBACK: usize = 50;

// [SOT:msg:digest] The agents section lines for open messages and for blocking ones that ended on a default.
pub struct MessagesPart {
    mailbox: Mailbox,
    cfg: AgentsCfg,
    /// Ended messages already shown once.
    reported: Mutex<HashSet<i64>>,
}

impl MessagesPart {
    pub fn new(mailbox: Mailbox, cfg: AgentsCfg) -> Self {
        Self { mailbox, cfg, reported: Mutex::new(HashSet::new()) }
    }
}

impl TurnPart for MessagesPart {
    fn section(&self) -> DynamicSection {
        DynamicSection::Agents
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if t.role != Role::Orchestrator {
                return None;
            }
            let (mailbox, session) = (self.mailbox.clone(), t.session.clone());
            let (open, recent) = tokio::task::spawn_blocking(move || (mailbox.open(&session), mailbox.recent(&session, LOOKBACK)))
                .await
                .ok()?;
            let mut lines: Vec<String> = Vec::new();
            if !open.is_empty() {
                let max = self.cfg.digest_max as usize;
                self.mailbox.mark_seen(&open.iter().take(max).filter(|m| m.blocking).map(|m| m.id).collect::<Vec<_>>());
                lines.push(listing(&open, max, false));
            }
            let mut reported = self.reported.lock().unwrap_or_else(|p| p.into_inner());
            let mut ended: Vec<_> = recent
                .iter()
                .filter(|m| m.blocking && matches!(m.status, MessageStatus::Expired | MessageStatus::Cancelled))
                .filter(|m| !matches!(m.kind, MessageKind::Progress | MessageKind::Redirect | MessageKind::Stop))
                .filter(|m| reported.insert(m.id))
                .collect();
            ended.sort_by_key(|m| m.id);
            for m in ended {
                let end = match (m.status, m.decision) {
                    (MessageStatus::Expired, Some(d)) => format!("default applied ({})", d.as_str()),
                    (MessageStatus::Expired, None) => "default applied".to_string(),
                    _ => "cancelled".to_string(),
                };
                lines.push(format!("#{} {} {}: {end}", m.id, m.from.0, m.kind.as_str()));
            }
            (!lines.is_empty()).then(|| lines.join("\n"))
        })
    }
}
