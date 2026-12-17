//! Compaction while the user is away, before the prompt cache lapses.

use std::time::Duration;

use teff_provider::CacheTtl;
use tokio::sync::mpsc::Receiver;
use tokio::time::Instant;

use crate::engine::{Runtime, Turn};
use crate::orchestrators::host::Host;
use crate::protocol::{Event, Op, SessionId};

/// How long before the cache lapses the compaction starts, so that it finishes in time.
const MARGIN: Duration = Duration::from_secs(60);

/// What the idle arm of the engine loop remembers between ticks.
#[derive(Debug, Default)]
pub struct IdleState {
    /// When the current idle period began.
    pub since: Option<Instant>,
    /// The turn number last seen; a new one starts a new idle period.
    pub turn: u32,
    /// Compacted in this idle period already.
    pub already: bool,
    /// The session last seen; another one starts a new idle period.
    pub session: Option<SessionId>,
}

// [SOT:kernel:idle] True from `ttl - 60 s` of idleness, when enabled, the context is used enough and nothing compacted yet.
pub fn due(enabled: bool, idle_for: Duration, ttl: Duration, used: f32, min_use: f32, already: bool) -> bool {
    enabled && !already && used >= min_use && idle_for >= ttl.saturating_sub(MARGIN)
}

fn lifetime(ttl: CacheTtl) -> Duration {
    match ttl {
        CacheTtl::FiveMinutes => Duration::from_secs(300),
        CacheTtl::OneHour => Duration::from_secs(3600),
        CacheTtl::Other(secs) => Duration::from_secs(u64::from(secs)),
    }
}

/// Called every 30 s while no turn runs; compacts when `due`, unless an op arrives first: that is returned (`Some(None)`: channel closed).
pub(crate) async fn on_tick(rt: &mut Runtime, host: &mut Host, ops: &mut Receiver<Op>) -> Option<Option<Op>> {
    if host.handoff.is_some() || host.stopping.is_some() {
        return None;
    }
    let link = host.cur().link();
    let slot = host.cur_mut();
    if slot.running.is_some() || slot.queued.is_some() {
        return None;
    }
    let st = slot.state.as_mut()?;
    if rt.idle.since.is_none() || rt.idle.turn != st.turn || rt.idle.session.as_ref() != Some(&st.session) {
        rt.idle = IdleState { since: Some(Instant::now()), turn: st.turn, already: false, session: Some(st.session.clone()) };
    }
    let since = rt.idle.since?;
    let shared = rt.shared().clone();
    let kernel = &shared.settings.workflow.kernel;
    let ttl = lifetime(shared.models.cache_policy(st.agent.role()).ttl);
    if !due(kernel.idle_compact, since.elapsed(), ttl, st.agent.context_used(), kernel.idle_min_use as f32, rt.idle.already) {
        return None;
    }
    // Set before the attempt, so a failed or cancelled compaction is not retried every tick.
    rt.idle.already = true;
    let compactor = rt.built.compactor.clone()?;
    // Not `Runtime::compact`: it reports a failure as an error, and an idle one is only a note.
    let io = rt.make_io(st.turn, &link);
    let mut turn = Turn::new(st.turn, &mut st.agent, &io, &shared);
    let done = tokio::select! {
        biased;
        op = ops.recv() => return Some(op),
        done = compactor.compact(&mut turn) => done,
    };
    if let Err(e) = done {
        rt.emit(Event::StatusNote { key: "idle".into(), text: format!("compaction failed: {e}") }).await;
    }
    None
}
