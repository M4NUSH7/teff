//! Open-message text shared by `list`, `spawn`'s early return and the digest, the `wait: true` loop and the responder probe.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use teff_store::now_ms;
use tokio::time::Instant;

use super::{Core, clip};
use crate::engine::wait_cancel;
use crate::mailbox::{Mailbox, Message, Responders};
use crate::protocol::{AgentId, SessionId, ToolStatus};
use crate::subagents::{Manager, inbox_text};
use crate::tool::{ToolCx, ToolOutput};

const BODY_SHOWN: usize = 300;
const POLL: Duration = Duration::from_millis(100);

/// True while an orchestrator call (`spawn` or `message {wait}`) waits on the session's agents.
pub struct WaiterProbe(Arc<Manager>);

impl WaiterProbe {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self(manager)
    }
}

impl Responders for WaiterProbe {
    fn available(&self, session: &SessionId) -> bool {
        self.0.has_waiter(session)
    }
}

/// `#id agent kind (due in Ns): subject`; a message with no deadline has no `(due ...)`.
pub(crate) fn line(m: &Message) -> String {
    let due = match m.due_ms {
        Some(due) if m.blocking => format!(" (due in {}s)", ((due - now_ms()).max(0) + 999) / 1000),
        _ => String::new(),
    };
    format!("#{} {} {}{due}: {}", m.id, m.from.0, m.kind.as_str(), m.subject)
}

/// Up to `max` lines, each with the start of the body when `bodies`, then `+N more`.
pub(crate) fn listing(messages: &[Message], max: usize, bodies: bool) -> String {
    let mut out: Vec<String> = Vec::new();
    for m in messages.iter().take(max) {
        out.push(line(m));
        let body = m.body.trim();
        if bodies && !body.is_empty() {
            out.push(format!("  {}", clip(&body.replace('\n', " "), BODY_SHOWN)));
        }
    }
    if messages.len() > max {
        out.push(format!("+{} more", messages.len() - max));
    }
    out.join("\n")
}

/// What `spawn` returns when it stops waiting for an open message.
pub(crate) fn paused_text(running: usize, finished: usize, messages: &[Message], max: usize) -> String {
    format!(
        "paused: {running} agents still running ({finished} finished). Open messages:\n{}\nAnswer with the message tool; use message {{\"wait\":true}} to wait for the rest.",
        listing(messages, max, true)
    )
}

/// Open blocking messages for the orchestrator that none of its calls has shown yet and that `agents` sent.
pub(crate) async fn unseen_from(mailbox: &Mailbox, session: &SessionId, agents: &HashSet<AgentId>) -> Vec<Message> {
    loop {
        let found: Vec<Message> =
            mailbox.open_blocking_unseen(session).into_iter().filter(|m| agents.contains(&m.from)).collect();
        if !found.is_empty() {
            return found;
        }
        tokio::select! {
            () = mailbox.changed() => {}
            () = tokio::time::sleep(POLL) => {}
        }
    }
}

fn cancelled() -> ToolOutput {
    let mut out = ToolOutput::failed("cancelled");
    out.status = ToolStatus::Cancelled;
    out
}

/// `message {"wait":true}`: returns on a result, a new blocking message, no running agent, cancel or the timeout.
pub(crate) async fn wait_for(core: &Core, cx: &ToolCx) -> ToolOutput {
    let cfg = &cx.settings.workflow.agents;
    let max = cfg.digest_max as usize;
    let deadline = Instant::now() + Duration::from_secs(u64::from(cfg.message_timeout_s));
    let _waiting = core.manager.waiter(&cx.session);
    let mut cancel = cx.cancel.clone();
    loop {
        let results = core.manager.take_unclaimed();
        if !results.is_empty() {
            return ToolOutput::ok(inbox_text(&results)).with_summary(format!("{} results", results.len()));
        }
        let unseen = core.mailbox.open_blocking_unseen(&cx.session);
        if !unseen.is_empty() {
            core.mailbox.mark_seen(&unseen.iter().map(|m| m.id).collect::<Vec<_>>());
            return ToolOutput::ok(format!("open messages:\n{}", listing(&unseen, max, true)))
                .with_summary(format!("{} open messages", unseen.len()));
        }
        if core.manager.active_count(&cx.session) == 0 {
            return ToolOutput::ok("no agents are running");
        }
        if *cancel.borrow_and_update() {
            return cancelled();
        }
        if Instant::now() >= deadline {
            return ToolOutput::ok("nothing new");
        }
        tokio::select! {
            () = core.mailbox.changed() => {}
            () = tokio::time::sleep(POLL) => {}
            () = wait_cancel(&mut cancel) => {}
            () = tokio::time::sleep_until(deadline) => {}
        }
    }
}
