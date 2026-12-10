use super::{LifecycleError, handoff, stubs, write_handoff};
use crate::engine::{Compactor, EngineError, Turn, wait_cancel};
use crate::facts::{Fact, FactKind};
use crate::hooks::HookEvent;
use crate::protocol::Event;
use futures_util::future::BoxFuture;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;
use teff_provider::{Message, Part, Role as MsgRole};
use tokio::time::Instant;

const SUMMARY_PREFIX: &str = "earlier in this session (summaries):";
const COMPILER_WAIT: Duration = Duration::from_secs(30);
const ROTATE_AT: f32 = 0.9;

pub struct Lifecycle {
    compact_at: f32,
    harness: crate::config::HarnessCell,
}

impl Lifecycle {
    pub fn new(compact_at: f32) -> Self {
        Self { compact_at, harness: crate::config::HarnessCell::default() }
    }

    pub fn with_harness(mut self, harness: crate::config::HarnessCell) -> Self {
        self.harness = harness;
        self
    }

    async fn rewrite(&self, t: &mut Turn<'_>) -> Result<(), LifecycleError> {
        let shared = t.shared().clone();
        let session = t.session().clone();
        let number = t.number();
        let role = t.agent().role();
        let before = t.agent().context_used();
        if !shared.harness.get().compaction {
            let file = write_handoff(&shared, &session, None).await?;
            let handoff = std::fs::read_to_string(&file)?;
            t.agent().context_mut().replace_history(vec![Message::user(handoff)]);
            t.io().emit(Event::Status {
                role, task: None, verb: "rotated".into(),
                target: format!("handoff {}", file.display()), reason: None,
            }).await;
            return Ok(());
        }
        let had_synthetic = t.agent().context().epoch() > 0;
        let history = t.agent().context().history().to_vec();
        let starts: Vec<_> = history
            .iter()
            .enumerate()
            .filter_map(|(i, message)| {
                (message.role == MsgRole::User
                    && !message
                        .parts
                        .iter()
                        .any(|p| matches!(p, Part::ToolResult { .. }))
                    && !(i == 0 && had_synthetic && synthetic(message)))
                .then_some(i)
            })
            .collect();
        shared.db.flush()?;
        let turn_numbers = shared.db.read(|c| {
            let mut query = c.prepare("SELECT DISTINCT turn FROM messages WHERE session_id=?1 AND role='user' ORDER BY turn")?;
            Ok(query.query_map([&session.0], |r| r.get::<_, u32>(0))?.collect::<Result<Vec<_>, _>>()?)
        })?;
        let fallback_start = number.saturating_sub(starts.len().saturating_sub(1) as u32);
        let turns: Vec<_> = if turn_numbers.len() >= starts.len() {
            turn_numbers[turn_numbers.len() - starts.len()..].to_vec()
        } else {
            (0..starts.len())
                .map(|i| fallback_start + i as u32)
                .collect()
        };
        let deadline = Instant::now() + COMPILER_WAIT;
        let mut cancel = t.io().cancel_rx();
        let compile = async {
            shared
                .hooks
                .fire(&HookEvent::PreCompact {
                    session: session.clone(),
                    context_used: before,
                })
                .await;
            loop {
                let mut complete = true;
                for turn in &turns {
                    if shared.facts.summary(&session, *turn)?.is_none() {
                        complete = false;
                    }
                }
                if complete {
                    return Ok::<_, LifecycleError>(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            result = tokio::time::timeout_at(deadline, compile) => { if let Ok(result) = result { result?; } }
            () = wait_cancel(&mut cancel) => return Err(LifecycleError::Invalid("cancelled".into())),
        }
        let decisions = shared
            .db
            .read(|c| teff_store::rows::decisions(c, &session.0))?;
        let understandings: BTreeMap<_, _> = decisions
            .iter()
            .filter_map(|d| d.understanding.as_ref().map(|u| (d.turn as u32, u)))
            .collect();
        let old_count = starts.len().saturating_sub(2);
        let has_summary = had_synthetic && history.first().is_some_and(synthetic);
        let mut summary = if has_summary {
            text(&history[0])
        } else {
            SUMMARY_PREFIX.to_string()
        };
        for i in 0..old_count {
            let turn = turns[i];
            if let Some(stored) = shared.facts.summary(&session, turn)? {
                let tags = if stored.sot_tags.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", stored.sot_tags.join(", "))
                };
                summary.push_str(&format!(
                    "\n- turn {turn} {}: {}{tags}",
                    stored.status,
                    one_line(&stored.summary)
                ));
            } else {
                let fallback = understandings
                    .get(&turn)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| text(&history[starts[i]]).chars().take(120).collect());
                summary.push_str(&format!("\n- turn {turn}: {}", one_line(&fallback)));
            }
        }
        let keep_start = starts.get(old_count).copied().unwrap_or(history.len());
        let mut kept = history[keep_start..].to_vec();
        let current_start = starts
            .last()
            .copied()
            .unwrap_or(keep_start)
            .saturating_sub(keep_start);
        let mut task = starts
            .last()
            .map(|i| text(&history[*i]))
            .unwrap_or_default();
        for title in handoff::plan_titles(&shared.db, &session)? {
            task.push('\n');
            task.push_str(&title);
        }
        let stub_count = stubs::replace(&shared, &mut kept, current_start, &task).await?;
        let mut replacement = Vec::new();
        if old_count > 0 || has_summary {
            replacement.push(Message::user(summary));
        }
        replacement.extend(kept);
        let window = t
            .agent()
            .last_call()
            .map(|c| c.window)
            .or_else(|| {
                shared
                    .models
                    .pick(t.agent().role())
                    .ok()
                    .map(|p| p.entry.context)
            })
            .unwrap_or(0);
        let mut estimate = t.agent().context().clone();
        estimate.replace_history(replacement.clone());
        let tokens: u64 = estimate.breakdown().rows.iter().map(|(_, n)| n).sum();
        let after = if window == 0 {
            0.0
        } else {
            tokens as f64 / window as f64
        };
        let rotated = if after >= f64::from(self.compact_at) {
            let file = write_handoff(&shared, &session, None).await?;
            replacement = vec![Message::user(std::fs::read_to_string(&file)?)];
            Some(file)
        } else {
            None
        };
        t.agent().context_mut().replace_history(replacement);
        let mut fact = Fact::new(FactKind::Turn);
        fact.detail = Some(
            json!({"compaction":{"before":before,"after":after,"stubs":stub_count,"summarised_turns":old_count}}),
        );
        shared.facts.record(&session, number, fact);
        t.io()
            .emit(Event::Status {
                role,
                task: None,
                verb: "compacted".into(),
                target: format!("{:.0}% -> {:.0}%", before * 100.0, after * 100.0),
                reason: None,
            })
            .await;
        if let Some(file) = rotated {
            t.io()
                .emit(Event::Status {
                    role,
                    task: None,
                    verb: "rotated".into(),
                    target: format!("handoff {}", file.display()),
                    reason: None,
                })
                .await;
        }
        Ok(())
    }
}

fn text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn synthetic(message: &Message) -> bool {
    matches!(message.parts.first(), Some(Part::Text(text)) if text.starts_with(SUMMARY_PREFIX) || text.starts_with("# Handoff "))
}

impl Compactor for Lifecycle {
    fn due(&self, context_used: f32) -> bool {
        context_used >= if self.harness.get().compaction { self.compact_at } else { ROTATE_AT }
    }
    fn compact<'a>(&'a self, t: &'a mut Turn<'_>) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            self.rewrite(t)
                .await
                .map_err(|e| EngineError::Internal(e.to_string()))
        })
    }
}
