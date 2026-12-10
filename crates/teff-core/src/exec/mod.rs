//! Owned child processes (plan section 11): every process a tool starts belongs to a
//! [`ProcessOwner`], so ending an agent, ending the session or killing teff leaves none
//! behind. Windows uses Job Objects (killed when the handle closes); Unix uses one process
//! group per child.

use std::collections::HashMap;
use std::io;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, OnceLock};

use futures_util::future::BoxFuture;
use tokio::process::{Child, Command};

use crate::hooks::{Hook, HookEvent, HookKind, HookReply};

#[cfg(windows)]
mod job_windows;
#[cfg(windows)]
use job_windows as sys;

#[cfg(unix)]
mod group_unix;
#[cfg(unix)]
use group_unix as sys;

/// Owns every child process spawned through it. Dropping the owner sweeps.
pub struct ProcessOwner {
    name: String,
    groups: Mutex<Vec<Arc<sys::Group>>>,
}

impl ProcessOwner {
    pub fn new(name: &str) -> io::Result<Self> {
        Ok(ProcessOwner {
            name: name.to_string(),
            groups: Mutex::new(Vec::new()),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Starts `cmd` as a member of this owner. The child (and what it starts) is killed by
    /// [`ProcessOwner::sweep`], by dropping the owner, and, on Windows, by teff ending.
    pub fn spawn(&self, mut cmd: Command) -> io::Result<OwnedChild> {
        sys::prepare(&mut cmd);
        let child = cmd.spawn()?;
        let group = Arc::new(sys::Group::attach(&child));
        let mut groups = self.lock();
        groups.retain(|g| Arc::strong_count(g) > 1 || !g.gone());
        groups.push(group.clone());
        drop(groups);
        Ok(OwnedChild { child, group })
    }

    /// Kills every live child tree.
    pub fn sweep(&self) {
        let groups = std::mem::take(&mut *self.lock());
        for g in &groups {
            g.terminate();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<sys::Group>>> {
        self.groups.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Drop for ProcessOwner {
    fn drop(&mut self) {
        self.sweep();
    }
}

/// A running child and the means to kill its whole tree.
pub struct OwnedChild {
    child: Child,
    group: Arc<sys::Group>,
}

impl OwnedChild {
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// The underlying child, for its pipes. Do not `kill` it; use [`OwnedChild::kill_tree`].
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await;
        self.group.note_exit();
        status
    }

    /// Kills the child and everything it started, then reaps the child.
    pub async fn kill_tree(&mut self) {
        sys::kill_tree(&self.group, &mut self.child).await;
        self.group.note_exit();
    }
}

impl Drop for OwnedChild {
    /// A child still running when its handle goes away (a cancelled tool call) takes its tree
    /// with it.
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.group.terminate();
        }
    }
}

type OwnerKey = (String, Option<String>);

/// The registry of owners: one per agent id plus the session's own.
#[derive(Default)]
pub struct Owners {
    map: Mutex<HashMap<OwnerKey, Arc<ProcessOwner>>>,
}

impl Owners {
    /// The owner of `agent` in `session` (`None`: the session's own agent), created on first
    /// use.
    pub fn owner(&self, session: &str, agent: Option<&str>) -> io::Result<Arc<ProcessOwner>> {
        let key = (session.to_string(), agent.map(str::to_string));
        let mut map = self.lock();
        if let Some(o) = map.get(&key) {
            return Ok(o.clone());
        }
        let name = match agent {
            Some(a) => format!("{session}/{a}"),
            None => session.to_string(),
        };
        let owner = Arc::new(ProcessOwner::new(&name)?);
        map.insert(key, owner.clone());
        Ok(owner)
    }

    /// Kills what one agent started and forgets its owner.
    pub fn sweep_agent(&self, session: &str, agent: &str) {
        let key = (session.to_string(), Some(agent.to_string()));
        let owner = self.lock().remove(&key);
        if let Some(o) = owner {
            o.sweep();
        }
    }

    /// Kills what every agent of a session started and forgets their owners.
    pub fn sweep_session(&self, session: &str) {
        let mut taken = Vec::new();
        self.lock().retain(|(s, _), o| {
            if s == session {
                taken.push(o.clone());
                false
            } else {
                true
            }
        });
        for o in taken {
            o.sweep();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<OwnerKey, Arc<ProcessOwner>>> {
        self.map.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub fn owners() -> &'static Owners {
    static OWNERS: OnceLock<Owners> = OnceLock::new();
    OWNERS.get_or_init(Owners::default)
}

/// Built-in hook: `SubagentStop` sweeps that agent's owner, `SessionEnd` sweeps the session's.
pub struct SweepHook;

impl Hook for SweepHook {
    fn name(&self) -> &str {
        "process-sweep"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(kind, HookKind::SubagentStop | HookKind::SessionEnd)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            let (session, agent) = match ev {
                HookEvent::SubagentStop { session, agent, .. } => {
                    (session.0.clone(), Some(agent.0.clone()))
                }
                HookEvent::SessionEnd { session } => (session.0.clone(), None),
                _ => return HookReply::default(),
            };
            // Killing a tree can wait on the OS; keep it off the async threads.
            let _ = tokio::task::spawn_blocking(move || match agent {
                Some(a) => owners().sweep_agent(&session, &a),
                None => owners().sweep_session(&session),
            })
            .await;
            HookReply::default()
        })
    }
}
