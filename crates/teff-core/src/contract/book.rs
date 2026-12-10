//! The per-agent contract registry, with grants and deviation counts.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use teff_store::Db;

use super::{Contract, Halt, UnapprovedNote};
use crate::protocol::AgentId;

/// The book could not be read; the caller refuses.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the contract book is unavailable")]
pub struct BookError;

// [SOT:contract:book] Registry of live contracts by agent: registration, grants and deviation counts.
pub struct ContractBook {
    contracts: Mutex<HashMap<AgentId, Contract>>,
    deviations: Mutex<HashMap<AgentId, u32>>,
    unapproved: Mutex<HashMap<AgentId, Vec<UnapprovedNote>>>,
    halts: Mutex<HashMap<AgentId, Halt>>,
    refused: Mutex<HashMap<(AgentId, String), String>>,
    /// The plan each agent last worked under.
    plans: Mutex<HashMap<AgentId, String>>,
    db: Arc<Db>,
}

impl ContractBook {
    pub fn new(db: Arc<Db>) -> Self {
        Self { contracts: Mutex::new(HashMap::new()), deviations: Mutex::new(HashMap::new()), unapproved: Mutex::new(HashMap::new()), halts: Mutex::new(HashMap::new()), refused: Mutex::new(HashMap::new()), plans: Mutex::new(HashMap::new()), db }
    }

    /// Keeps the contract and stores its JSON in `subagent_runs.contract` (a missing row is ignored).
    pub fn register(&self, c: Contract) {
        let (json, parent, agent) = (serde_json::to_string(&c), c.session.0.clone(), c.agent.0.clone());
        recover(&self.contracts).insert(c.agent.clone(), c);
        if let Ok(json) = json {
            self.db.submit(move |tx| {
                tx.execute("UPDATE subagent_runs SET contract = ?1 WHERE parent_session = ?2 AND agent_id = ?3", (json, parent, agent))?;
                Ok(())
            });
        }
    }

    pub fn get(&self, agent: &AgentId) -> Option<Contract> {
        self.lookup(agent).ok().flatten()
    }

    /// Like `get`, but a poisoned book is an error instead of an empty answer.
    pub fn lookup(&self, agent: &AgentId) -> Result<Option<Contract>, BookError> {
        let map = self.contracts.lock().map_err(|_| BookError)?;
        Ok(map.get(agent).cloned())
    }

    /// Records an exact file approved for the agent.
    pub fn grant(&self, agent: &AgentId, rel: &str) {
        if let Some(c) = recover(&self.contracts).get_mut(agent)
            && !c.grants.iter().any(|g| g == rel)
        {
            c.grants.push(rel.to_string());
        }
    }

    /// Counts one deviation and returns the new count.
    pub fn bump_deviations(&self, agent: &AgentId) -> u32 {
        let mut counts = recover(&self.deviations);
        let n = counts.entry(agent.clone()).or_insert(0);
        *n += 1;
        *n
    }

    /// Counts one unapproved deviation (what was attempted) and returns the new count; approvals never call this.
    pub fn note_unapproved(&self, agent: &AgentId, what: &str, no_reason: bool) -> u32 {
        let mut all = recover(&self.unapproved);
        let list = all.entry(agent.clone()).or_default();
        list.push(UnapprovedNote { what: what.to_string(), no_reason });
        list.len() as u32
    }

    /// What the agent attempted without approval, oldest first.
    pub fn unapproved(&self, agent: &AgentId) -> Vec<UnapprovedNote> {
        recover(&self.unapproved).get(agent).cloned().unwrap_or_default()
    }

    /// Records that the agent reached its stop threshold.
    pub fn set_halt(&self, agent: &AgentId, halt: Halt) {
        recover(&self.halts).insert(agent.clone(), halt);
    }

    /// Forgets the verdict and the unapproved count, as when the user sends a stopped agent a new message.
    pub fn clear_halt(&self, agent: &AgentId) {
        recover(&self.halts).remove(agent);
        recover(&self.unapproved).remove(agent);
    }

    /// The stop or kill verdict for the agent, if the gate gave one.
    pub fn halted(&self, agent: &AgentId) -> Option<Halt> {
        recover(&self.halts).get(agent).cloned()
    }

    /// Replaces the registered contract of an agent, keeping its grants when the task is the same.
    pub fn replace(&self, c: Contract) {
        let mut map = recover(&self.contracts);
        let kept = map.get(&c.agent).filter(|old| old.task == c.task).map(|old| old.grants.clone()).unwrap_or_default();
        map.insert(c.agent.clone(), Contract { grants: kept, ..c });
    }

    /// Starts a plan for the agent: a different `marker` forgets its deviation counts, refusals and verdict.
    pub fn begin_plan(&self, agent: &AgentId, marker: &str) {
        if recover(&self.plans).insert(agent.clone(), marker.to_string()).is_some_and(|old| old == marker) {
            return;
        }
        recover(&self.deviations).remove(agent);
        recover(&self.unapproved).remove(agent);
        recover(&self.halts).remove(agent);
        recover(&self.refused).retain(|(who, _), _| who != agent);
    }

    // [SOT:contract:refused] A deviation already refused to an agent, by key, with its reason.
    pub fn note_refused(&self, agent: &AgentId, key: &str, reason: &str) {
        recover(&self.refused).insert((agent.clone(), key.to_string()), reason.to_string());
    }

    /// The reason a deviation with this key was refused to the agent before.
    pub fn refused(&self, agent: &AgentId, key: &str) -> Option<String> {
        recover(&self.refused).get(&(agent.clone(), key.to_string())).cloned()
    }
}

fn recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poisoned_book_is_an_error_not_an_empty_answer() {
        let dir = tempfile::tempdir().unwrap();
        let book = Arc::new(ContractBook::new(Arc::new(Db::open(&dir.path().join("t").join("teff.db")).unwrap())));
        let held = book.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.contracts.lock().unwrap();
            panic!("poison the book");
        })
        .join();
        assert_eq!(book.lookup(&AgentId("w-1".into())), Err(BookError));
    }
}
