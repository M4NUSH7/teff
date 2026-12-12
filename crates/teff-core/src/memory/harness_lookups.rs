//! What the harness asks memory for on its own: a path's first touch and a plan's paths (47-12).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_gate::evidence::MemoryRef;
use teff_store::Db;

use crate::config::Settings;
use crate::gate::MemorySource;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};

// [SOT:mem:lookups] On the first touch of a path in a session, one line naming the decisions and failures recorded on it.
pub struct PathTouch {
    pub db: Arc<Db>,
    pub settings: Arc<Settings>,
    /// The paths already looked up, by session id.
    pub seen: Mutex<HashMap<String, HashSet<String>>>,
}

impl PathTouch {
    pub fn new(db: Arc<Db>, settings: Arc<Settings>) -> Self {
        PathTouch { db, settings, seen: Mutex::new(HashMap::new()) }
    }
}

impl Hook for PathTouch {
    fn name(&self) -> &str {
        "memory-path-touch"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::PostTool
    }

    fn run<'a>(&'a self, _ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        unimplemented!("47-12: PathTouch::run")
    }
}

/// Up to five lines `contradicts ID: LINE` for live decisions on `paths`, newest first, then the failure lines for `paths`.
pub fn plan_notes(_db: &Db, _paths: &[String]) -> Vec<String> {
    unimplemented!("47-12: plan_notes")
}

/// A gate memory source that adds `plan_notes` to the failures of the source it wraps.
pub struct PlanMemory<M: MemorySource> {
    pub delegate: M,
    pub db: Arc<Db>,
}

impl<M: MemorySource> PlanMemory<M> {
    pub fn new(delegate: M, db: Arc<Db>) -> Self {
        PlanMemory { delegate, db }
    }
}

impl<M: MemorySource> MemorySource for PlanMemory<M> {
    fn candidates(&self, _text: &str, _n: usize) -> Vec<MemoryRef> {
        unimplemented!("47-12: PlanMemory::candidates")
    }

    fn failures(&self, _paths: &[String]) -> Vec<String> {
        unimplemented!("47-12: PlanMemory::failures")
    }
}
