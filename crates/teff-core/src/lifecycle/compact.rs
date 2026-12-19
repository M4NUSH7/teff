use super::{LifecycleError, handoff, stubs, write_handoff};
use crate::agent::join_text;
use crate::engine::{Compactor, EngineError, Turn, wait_cancel};
use crate::facts::{Fact, FactKind, codec};
use crate::hooks::HookEvent;
use crate::kernel::milestone::BRIEF_MARK;
use crate::protocol::{ActivityPhase, Event, TextKind};
use crate::trouble;
use futures_util::future::BoxFuture;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;
use teff_provider::{Message, Part, Role as MsgRole};
use teff_store::Db;
use crate::protocol::SessionId;
use tokio::time::Instant;

const SUMMARY_PREFIX: &str = "earlier in this session (summaries):";
const COMPILER_WAIT: Duration = Duration::from_secs(30);
const ROTATE_AT: f32 = 0.9;

pub struct Lifecycle {
    compact_at: f32,
    harness: crate::config::HarnessCell,
    kernel: bool,
}

impl Lifecycle {
    pub fn new(compact_at: f32) -> Self {
        Self { compact_at, harness: crate::config::HarnessCell::default(), kernel: false }
    }

    /// In kernel mode the boundary scheduler compacts, so the turn-end check is never due.
    pub fn with_kernel(mut self, kernel: bool) -> Self {
        self.kernel = kernel;
        self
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
        let last_window = t.agent().last_call().map(|c| c.window);
        let before = t.agent().context_used();
        let before_tokens: u64 = t.agent().context().breakdown().rows.iter().map(|(_, n)| n).sum();
        let window = last_window
            .or_else(|| shared.models.pick(role).ok().map(|p| p.entry.context))
            .unwrap_or(0);
        // The last call can report less than the history now holds, so the larger of the two counts.
        let reported_before = if window > 0 { before.max(before_tokens as f32 / window as f32) } else { before };
        let has_assistant = t.agent().context().history().iter().any(|m| m.role == MsgRole::Assistant);
        if !has_assistant || (window > 0 && reported_before < 0.05) {
            t.io()
                .emit(Event::Text {
                    kind: TextKind::Finding,
                    text: "Nothing to compact yet.".into(),
                    done: true,
                })
                .await;
            return Ok(());
        }
        if shared.settings.workflow.kernel.enabled {
            return rewrite_from_log(t).await;
        }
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
        shared.db.flush()?;
        let stored: Vec<UserRow> = shared.db.read(|c| {
            let mut query = c.prepare("SELECT turn, origin, content FROM messages WHERE session_id=?1 AND role='user' ORDER BY turn, seq")?;
            let rows = query.query_map([&session.0], |r| {
                let origin: Option<String> = r.get(1)?;
                let content: Option<String> = r.get(2)?;
                Ok((r.get(0)?, origin.as_deref() == Some("harness"), content.unwrap_or_default()))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })?;
        let found = turn_starts(&history, had_synthetic, &stored);
        let starts: Vec<usize> = found.iter().map(|(i, _)| *i).collect();
        let turn_numbers: Vec<u32> = stored.iter().map(|row| row.0).collect();
        let fallback_start = number.saturating_sub(starts.len().saturating_sub(1) as u32);
        let turns: Vec<u32> = found
            .iter()
            .enumerate()
            .map(|(i, (_, turn))| turn.unwrap_or(fallback_start + i as u32))
            .collect();
        let old_count = starts.len().saturating_sub(2);
        let deadline = Instant::now() + COMPILER_WAIT;
        let mut cancel = t.io().cancel_rx();
        let compile = async {
            shared
                .hooks
                .fire(&HookEvent::PreCompact {
                    session: session.clone(),
                    context_used: reported_before,
                })
                .await;
            loop {
                let mut complete = true;
                // Only a summarised turn needs its summary, and a numbered fallback turn may not exist.
                for turn in turns[..old_count].iter().filter(|turn| turn_numbers.contains(turn)) {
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
        crate::engine::fire_memory_writes(&shared, &session).await;
        let decisions = shared
            .db
            .read(|c| teff_store::rows::decisions(c, &session.0))?;
        let understandings: BTreeMap<_, _> = decisions
            .iter()
            .filter_map(|d| d.understanding.as_ref().map(|u| (d.turn as u32, u)))
            .collect();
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
        let mut estimate = t.agent().context().clone();
        estimate.replace_history(replacement.clone());
        let mut after_tokens: u64 = estimate.breakdown().rows.iter().map(|(_, n)| n).sum();
        let mut after = if window == 0 {
            0.0
        } else {
            after_tokens as f64 / window as f64
        };
        let known = window != 0;
        let rotated = if after >= f64::from(self.compact_at) {
            let file = write_handoff(&shared, &session, None).await?;
            replacement = vec![Message::user(std::fs::read_to_string(&file)?)];
            estimate.replace_history(replacement.clone());
            after_tokens = estimate.breakdown().rows.iter().map(|(_, n)| n).sum();
            after = if window == 0 {
                0.0
            } else {
                after_tokens as f64 / window as f64
            };
            Some(file)
        } else {
            None
        };
        t.agent().context_mut().replace_history(replacement);
        let mut fact = Fact::new(FactKind::Turn);
        fact.detail = Some(
            json!({"compaction":{"before":reported_before,"after":after,"stubs":stub_count,"summarised_turns":old_count}}),
        );
        shared.facts.record(&session, number, fact);
        t.io()
            .emit(Event::Status {
                role,
                task: None,
                verb: "compacted".into(),
                target: change(known, reported_before, after, before_tokens, after_tokens),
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

/// A stored user message: its turn, whether the harness wrote it, and its text.
type UserRow = (u32, bool, String);

// [SOT:lifecycle:turn-starts] The first message the user wrote in each turn, as (history index, stored turn).
fn turn_starts(history: &[Message], had_synthetic: bool, stored: &[UserRow]) -> Vec<(usize, Option<u32>)> {
    let mut before = stored.len();
    let mut starts = Vec::new();
    // Newest first: the history is the tail of the log, so each message matches the last unused row with its text.
    for (i, message) in history.iter().enumerate().rev() {
        if message.role != MsgRole::User
            || message.parts.iter().any(|p| matches!(p, Part::ToolResult { .. }))
            || (i == 0 && had_synthetic && synthetic(message))
        {
            continue;
        }
        let said = join_text(&message.parts);
        let at = stored[..before].iter().rposition(|row| row.2 == said);
        if let Some(at) = at {
            before = at;
            if stored[at].1 {
                continue;
            }
        }
        starts.push((i, at.map(|at| stored[at].0)));
    }
    starts.reverse();
    // A message queued during a turn does not start another one.
    starts.dedup_by(|later, earlier| later.1.is_some() && later.1 == earlier.1);
    starts
}

/// Kernel mode: the history is rebuilt from the log with the softest cut that fits.
async fn rewrite_from_log(t: &mut Turn<'_>) -> Result<(), LifecycleError> {
    let shared = t.shared().clone();
    let session = t.session().clone();
    let number = t.number();
    let role = t.agent().role();
    let last_window = t.agent().last_call().map(|c| c.window);
    let before = t.agent().context_used();
    let before_tokens: u64 = t.agent().context().breakdown().rows.iter().map(|(_, n)| n).sum();
    let mut cancel = t.io().cancel_rx();
    let event = HookEvent::PreCompact { session: session.clone(), context_used: before };
    tokio::select! {
        _ = tokio::time::timeout(COMPILER_WAIT, shared.hooks.fire(&event)) => {}
        () = wait_cancel(&mut cancel) => return Err(LifecycleError::Invalid("cancelled".into())),
    }
    crate::engine::fire_memory_writes(&shared, &session).await;
    let window = t
        .agent()
        .last_call()
        .map(|c| c.window)
        .or_else(|| shared.models.pick(t.agent().role()).ok().map(|p| p.entry.context))
        .unwrap_or(0);
    let reported_before = if last_window.is_some_and(|w| w > 0) {
        before
    } else if window > 0 {
        before_tokens as f32 / window as f32
    } else {
        before
    };
    let hard_limit = shared.settings.config.context.compact_hard;
    for (name, cut) in [("soft", Cut::soft()), ("hard", Cut::hard()), ("harder", Cut::harder(3))] {
        let (history, stubbed) =
            rebuild(&shared.db, &session, &cut).map_err(LifecycleError::Invalid)?;
        let mut estimate = t.agent().context().clone();
        estimate.replace_history(history.clone());
        let tokens: u64 = estimate.breakdown().rows.iter().map(|(_, n)| n).sum();
        let after = if window == 0 { 0.0 } else { tokens as f64 / window as f64 };
        if after >= hard_limit {
            continue;
        }
        // Only the cut that is used stores its blobs, so every stub in the history resolves.
        for original in &stubbed {
            teff_store::blobs::put(&shared.db, &shared.folder, original.as_bytes())?;
        }
        t.agent().context_mut().replace_history(history);
        let mut fact = Fact::new(FactKind::Turn);
        fact.detail = Some(
            json!({"compaction":{"before":reported_before,"after":after,"stubs":stubbed.len(),"summarised_turns":0,"cut":name}}),
        );
        shared.facts.record(&session, number, fact);
        t.io()
            .emit(Event::Status {
                role,
                task: None,
                verb: "compacted".into(),
                target: change(window != 0, reported_before, after, before_tokens, tokens),
                reason: None,
            })
            .await;
        return Ok(());
    }
    Err(LifecycleError::Invalid("cannot fit".into()))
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

/// `62% -> 18%` when the window is known, else `31k -> 9k tokens`.
fn change(known: bool, before: f32, after: f64, before_tokens: u64, after_tokens: u64) -> String {
    let thousands = |n: u64| if n >= 1000 { format!("{}k", (n + 500) / 1000) } else { n.to_string() };
    if known {
        format!("{:.0}% -> {:.0}%", before * 100.0, after * 100.0)
    } else {
        format!("{} -> {} tokens", thousands(before_tokens), thousands(after_tokens))
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn synthetic(message: &Message) -> bool {
    matches!(message.parts.first(), Some(Part::Text(text)) if text.starts_with(SUMMARY_PREFIX) || text.starts_with("# Handoff "))
}

/// The activity a compaction starts with: it works on the older messages.
fn compacting() -> (ActivityPhase, Option<String>) {
    (ActivityPhase::Compacting, Some("the older messages".to_owned()))
}

impl Compactor for Lifecycle {
    fn due(&self, context_used: f32) -> bool {
        !self.kernel && context_used >= if self.harness.get().compaction { self.compact_at } else { ROTATE_AT }
    }
    // `Compacting` at the start and `Idle` at the end, also when it fails or is stopped.
    fn compact<'a>(&'a self, t: &'a mut Turn<'_>) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let (phase, detail) = compacting();
            t.io().activity(phase, detail).await;
            let done = self.rewrite(t).await;
            let stopped = done.is_err() && t.io().cancelled();
            t.io().activity(ActivityPhase::Idle, None).await;
            match done {
                Ok(()) => Ok(()),
                Err(_) if stopped => {
                    let text = trouble::build("Compaction stopped", "nothing was changed", "/compact to try again");
                    t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
                    Ok(())
                }
                Err(e) => Err(EngineError::Internal(e.to_string())),
            }
        })
    }
}

/// How much of the log a rebuild keeps whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub keep_recent_turns: u32,
    pub stub_min_len: usize,
}

impl Cut {
    /// Keeps 6 turns whole and stubs results over 1000 characters.
    pub fn soft() -> Cut {
        Cut { keep_recent_turns: 6, stub_min_len: 1000 }
    }

    /// Keeps 2 turns whole and stubs results over 300 characters.
    pub fn hard() -> Cut {
        Cut { keep_recent_turns: 2, stub_min_len: 300 }
    }

    /// Keeps 1 turn whole and stubs results over 100 characters; `n` is only for the log line.
    pub fn harder(_n: u32) -> Cut {
        Cut { keep_recent_turns: 1, stub_min_len: 100 }
    }

    /// As `rebuild_history`, with the full text of every stubbed result, to store as blobs.
    pub(crate) fn rebuild_with_originals(&self, db: &Db, session: &SessionId) -> Result<(Vec<Message>, Vec<String>), String> {
        rebuild(db, session, self)
    }
}

// [SOT:kernel:rebuild] The history built from the `messages` rows of the session alone, old tool results as named stubs.
pub fn rebuild_history(db: &Db, session: &SessionId, cut: &Cut) -> Result<Vec<Message>, String> {
    rebuild(db, session, cut).map(|(history, _)| history)
}

/// The rebuilt history and the full text of every result it replaced with a stub.
fn rebuild(db: &Db, session: &SessionId, cut: &Cut) -> Result<(Vec<Message>, Vec<String>), String> {
    db.flush().map_err(|e| e.to_string())?;
    let rows = db
        .read(|c| teff_store::rows::messages(c, &session.0))
        .map_err(|e| e.to_string())?;
    let mut turns: Vec<i64> = Vec::new();
    // The project folder, where image blobs live, is the folder of the database.
    let folder = db.path().parent().ok_or("the database has no folder")?;
    let mut log = Vec::with_capacity(rows.len());
    for row in rows {
        turns.push(row.turn);
        let role = match row.role.as_str() {
            "user" => MsgRole::User,
            "assistant" => MsgRole::Assistant,
            "tool" => MsgRole::Tool,
            _ => continue,
        };
        let parts = match (row.blocks, row.content) {
            (Some(blocks), _) => codec::from_blocks(&blocks, folder)
                .map_err(|e| format!("message {} cannot be read: {e}", row.id))?,
            (None, Some(text)) => vec![Part::Text(text)],
            (None, None) => continue,
        };
        let mut parts = parts;
        // The latest brief row starts the log: earlier rows are not replayed.
        if role == MsgRole::User
            && let Some(Part::Text(first)) = parts.first_mut()
            && let Some(rest) = first.strip_prefix(BRIEF_MARK)
        {
            *first = rest.to_string();
            log.clear();
            turns.clear();
            turns.push(row.turn);
        }
        log.push((row.turn, Message { role, parts }));
    }
    turns.dedup();
    let older = turns.len().saturating_sub(cut.keep_recent_turns as usize);
    let recent_from = turns.get(older).copied().unwrap_or(i64::MAX);

    let mut history = Vec::with_capacity(log.len());
    let mut stubbed = Vec::new();
    // Calls of the last assistant message that still await their result: id to name and target.
    let mut open: HashMap<String, (String, String)> = HashMap::new();
    for (i, (turn, logged)) in log.iter().enumerate() {
        let mut message = logged.clone();
        match message.role {
            MsgRole::Assistant => {
                let answered: HashSet<&str> = log[i + 1..]
                    .iter()
                    .take_while(|(_, m)| m.role == MsgRole::Tool)
                    .flat_map(|(_, m)| &m.parts)
                    .filter_map(|part| match part {
                        Part::ToolResult { id, .. } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                open.clear();
                message.parts.retain(|part| {
                    let Part::ToolCall { id, name, args } = part else {
                        return true;
                    };
                    let paired = answered.contains(id.as_str());
                    if paired {
                        open.insert(id.clone(), (name.clone(), stubs::call_target(args)));
                    }
                    paired
                });
                let lost_a_call = message.parts.len() < logged.parts.len();
                if lost_a_call && message.parts.iter().all(|p| matches!(p, Part::Thinking { .. })) {
                    continue;
                }
            }
            MsgRole::Tool => message.parts.retain_mut(|part| {
                let Part::ToolResult { id, content, .. } = part else {
                    return true;
                };
                let Some((tool, target)) = open.remove(id) else {
                    return false;
                };
                if *turn < recent_from && content.len() > cut.stub_min_len {
                    let sha = crate::sha::sha256_hex(content.as_bytes());
                    let stub = stubs::stub_text(&tool, &target, content, &sha);
                    stubbed.push(std::mem::replace(content, stub));
                }
                true
            }),
            MsgRole::User => open.clear(),
        }
        if !message.parts.is_empty() {
            history.push(message);
        }
    }
    check_roles(&history)?;
    Ok((history, stubbed))
}

// [SOT:kernel:roles] `Err` when a tool result sits outside a `Tool` message or a user message holds stub text.
pub fn check_roles(messages: &[Message]) -> Result<(), String> {
    for (i, message) in messages.iter().enumerate() {
        for part in &message.parts {
            match part {
                Part::ToolResult { .. } if message.role != MsgRole::Tool => {
                    return Err(format!("message {i}: a tool result outside a tool message"));
                }
                Part::Text(text) if message.role == MsgRole::User && holds_stub(text) => {
                    return Err(format!("message {i}: stub text in a user message"));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn holds_stub(text: &str) -> bool {
    const BLOB: &str = "; full result: blob ";
    text.match_indices(BLOB).any(|(at, _)| {
        let rest = &text[at + BLOB.len()..];
        let hex = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        hex > 0 && rest[hex..].starts_with(']') && text[..at].contains("[stub: ")
    })
}

#[cfg(test)]
mod compacting_words {
    use super::*;

    /// Fails before the unit: the compaction started with no detail, so the screen had nothing to say it works on.
    #[test]
    fn compaction_says_what_it_works_on() {
        assert_eq!(compacting(), (ActivityPhase::Compacting, Some("the older messages".to_owned())));
    }
}
