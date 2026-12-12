//! File leases: overlapping write sets run one after another; under `single_writer` any two writers do.

use std::sync::Mutex;

use tokio::sync::Notify;

use crate::gate::LeaseCheck;
use crate::protocol::AgentId;
use crate::tool::WriteSet;

#[derive(Default)]
pub struct Leases {
    held: Mutex<Vec<(AgentId, WriteSet)>>,
    freed: Notify,
    /// True when one writer holds the lease, whether or not the sets overlap.
    single: bool,
}

impl Leases {
    pub fn new() -> Self {
        Self::default()
    }

    // [SOT:agents:lease] Leases where one writer holds at a time, whether or not the sets overlap.
    pub fn single_writer() -> Self {
        Leases { single: true, ..Self::default() }
    }

    /// Takes the lease if no other agent's set overlaps; false: someone holds a part of it.
    pub fn try_acquire(&self, agent: &AgentId, ws: &WriteSet) -> bool {
        let mut held = self.lock();
        let blocked = if self.single {
            !ws.entries.is_empty() && held.iter().any(|(who, _)| who != agent)
        } else {
            held.iter().any(|(who, set)| who != agent && overlaps(set, ws))
        };
        if blocked {
            return false;
        }
        held.retain(|(who, _)| who != agent);
        if !ws.entries.is_empty() {
            held.push((agent.clone(), ws.clone()));
        }
        true
    }

    /// Waits while a held set overlaps `ws` (single writer: while any other agent holds one), then holds it.
    pub async fn acquire(&self, agent: &AgentId, ws: &WriteSet) {
        loop {
            let notified = self.freed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.try_acquire(agent, ws) {
                return;
            }
            notified.await;
        }
    }

    /// Adds one exact file to the agent's lease; `Err(holder)`: another agent's set overlaps it (single writer: holds any).
    pub fn extend(&self, agent: &AgentId, rel: &str) -> Result<(), AgentId> {
        let one = WriteSet { entries: vec![rel.to_string()] };
        let mut held = self.lock();
        if let Some((who, _)) = held.iter().find(|(who, set)| who != agent && (self.single || overlaps(set, &one))) {
            return Err(who.clone());
        }
        match held.iter_mut().find(|(who, _)| who == agent) {
            Some((_, set)) if set.allows(rel) => {}
            Some((_, set)) => set.entries.push(rel.to_string()),
            None => held.push((agent.clone(), one)),
        }
        Ok(())
    }

    pub fn release(&self, agent: &AgentId) {
        self.lock().retain(|(who, _)| who != agent);
        self.freed.notify_waiters();
    }

    /// The agent whose held set allows `rel`, if any.
    pub fn holder_of(&self, rel: &str) -> Option<AgentId> {
        self.lock().iter().find(|(_, set)| set.allows(rel)).map(|(who, _)| who.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(AgentId, WriteSet)>> {
        self.held.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl LeaseCheck for Leases {
    /// A subagent holds what its set allows; the session agent holds what no subagent leased.
    fn holds(&self, agent: Option<&AgentId>, rel: &str) -> bool {
        let held = self.lock();
        match agent {
            Some(agent) => held.iter().any(|(who, set)| who == agent && set.allows(rel)),
            None => !held.iter().any(|(_, set)| set.allows(rel)),
        }
    }
}

/// Equal files, or one entry is a folder prefix (`a/`) of the other.
pub fn overlaps(a: &WriteSet, b: &WriteSet) -> bool {
    a.entries.iter().any(|x| b.entries.iter().any(|y| entries_overlap(x, y)))
}

fn entries_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (norm(a), norm(b));
    if a == b {
        return true;
    }
    (a.ends_with('/') && b.starts_with(&a)) || (b.ends_with('/') && a.starts_with(&b))
}

fn norm(entry: &str) -> String {
    let e = entry.replace('\\', "/");
    let e = e.trim_start_matches("./");
    if cfg!(windows) { e.to_lowercase() } else { e.to_string() }
}
