//! The shell jobs of a session: every command the user or an agent runs, its state and its output tail.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::watch;

use crate::protocol::{Event, JobId, JobInfo, JobOrigin, JobState};

/// Ended jobs kept in the list; the oldest go first.
const KEEP_ENDED: usize = 100;
/// Output kept per job.
const TAIL_BYTES: usize = 64 * 1024;
/// Background commands that may run at once.
pub const MAX_BACKGROUND: usize = 8;
/// What a masked job is listed as.
const HIDDEN_COMMAND: &str = "hidden command";
/// How long `end_all` waits for the killed trees to be reaped.
const END_ALL_WAIT: Duration = Duration::from_secs(5);

/// What a command needs to be listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewJob {
    pub origin: JobOrigin,
    pub command: String,
    /// The command text and its output are kept from the list.
    pub masked: bool,
    pub background: bool,
}

struct Entry {
    info: JobInfo,
    tail: Vec<u8>,
    kill: watch::Sender<bool>,
}

#[derive(Default)]
struct Table {
    last: u32,
    entries: Vec<Entry>,
    /// States not sent yet, oldest first; a newer state of a job replaces its older one.
    pending: VecDeque<JobInfo>,
    /// A task is sending `pending`, so nothing else may jump ahead of it.
    sending: bool,
}

impl Table {
    fn entry(&mut self, id: JobId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.info.id == id)
    }

    /// Drops the oldest ended jobs beyond the limit.
    fn trim(&mut self) {
        let ended = self.entries.iter().filter(|e| e.info.state != JobState::Running).count();
        let mut excess = ended.saturating_sub(KEEP_ENDED);
        self.entries.retain(|e| {
            if excess > 0 && e.info.state != JobState::Running {
                excess -= 1;
                false
            } else {
                true
            }
        });
    }
}

type Shared = Arc<Mutex<Table>>;

fn lock(table: &Shared) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(|p| p.into_inner())
}

fn now() -> u64 {
    u64::try_from(teff_store::now_ms()).unwrap_or(0)
}

/// Sends the state of a job in order, so an end is never followed by an older state; a full channel hands the rest to one task.
fn announce(table: &Shared, events: &Sender<Event>, info: JobInfo) {
    let mut guard = lock(table);
    guard.pending.retain(|queued| queued.id != info.id);
    guard.pending.push_back(info);
    if guard.sending {
        return;
    }
    while let Some(next) = guard.pending.pop_front() {
        match events.try_send(Event::Job { job: next }) {
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(Event::Job { job })) => {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    guard.pending.push_front(job);
                    guard.sending = true;
                    runtime.spawn(send_pending(table.clone(), events.clone()));
                }
                return;
            }
            Err(TrySendError::Full(_)) => {}
        }
    }
}

/// Sends what `announce` could not, in order, until nothing is left.
async fn send_pending(table: Shared, events: Sender<Event>) {
    loop {
        let next = {
            let mut guard = lock(&table);
            let next = guard.pending.pop_front();
            if next.is_none() {
                guard.sending = false;
            }
            next
        };
        let Some(job) = next else { return };
        if events.send(Event::Job { job }).await.is_err() {
            let mut guard = lock(&table);
            guard.pending.clear();
            guard.sending = false;
            return;
        }
    }
}

/// The registry of the jobs of one process.
// [SOT:jobs:registry] Running and ended commands of a session, with their output tails.
pub struct Jobs {
    events: Sender<Event>,
    table: Shared,
}

impl Jobs {
    pub fn new(events: Sender<Event>) -> Self {
        Self { events, table: Arc::new(Mutex::new(Table::default())) }
    }

    /// The channel the registry reports on; a job that outlives its command tells its end here.
    pub fn events(&self) -> &Sender<Event> {
        &self.events
    }

    /// Lists the command and sends its `Running` state.
    pub fn start(&self, job: NewJob) -> JobHandle {
        let (kill, killed) = watch::channel(false);
        let info = {
            let mut table = lock(&self.table);
            table.last += 1;
            let info = JobInfo {
                id: JobId(table.last),
                origin: job.origin,
                command: if job.masked { HIDDEN_COMMAND.to_string() } else { job.command },
                masked: job.masked,
                background: job.background,
                state: JobState::Running,
                started_ms: now(),
                ended_ms: None,
            };
            table.entries.push(Entry { info: info.clone(), tail: Vec::new(), kill });
            info
        };
        let id = info.id;
        announce(&self.table, &self.events, info);
        JobHandle { id, table: self.table.clone(), events: self.events.clone(), killed }
    }

    pub fn list(&self) -> Vec<JobInfo> {
        lock(&self.table).entries.iter().map(|e| e.info.clone()).collect()
    }

    /// Background jobs that are running now.
    pub fn running_background(&self) -> usize {
        lock(&self.table).entries.iter().filter(|e| e.info.background && e.info.state == JobState::Running).count()
    }

    /// True when the job was running.
    pub fn kill(&self, job: JobId) -> bool {
        let mut table = lock(&self.table);
        match table.entry(job) {
            Some(entry) if entry.info.state == JobState::Running => {
                entry.kill.send_replace(true);
                true
            }
            _ => false,
        }
    }

    /// The output tail and whether the job is over; `None` for an unknown or masked job.
    pub fn output(&self, job: JobId) -> Option<(String, bool)> {
        let mut table = lock(&self.table);
        let entry = table.entry(job)?;
        if entry.info.masked {
            return None;
        }
        let text = String::from_utf8_lossy(&entry.tail).replace("\r\n", "\n");
        Some((text, entry.info.state != JobState::Running))
    }

    /// Kills every running job with its process tree.
    pub async fn end_all(&self) {
        for entry in lock(&self.table).entries.iter().filter(|e| e.info.state == JobState::Running) {
            entry.kill.send_replace(true);
        }
        let limit = tokio::time::Instant::now() + END_ALL_WAIT;
        while tokio::time::Instant::now() < limit && lock(&self.table).entries.iter().any(|e| e.info.state == JobState::Running) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

/// The running side of a job: the code that runs the command holds it.
pub struct JobHandle {
    id: JobId,
    table: Shared,
    events: Sender<Event>,
    killed: watch::Receiver<bool>,
}

impl JobHandle {
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Adds output to the tail; the tail starts at a line start once it is full.
    pub fn push(&self, bytes: &[u8]) {
        let mut table = lock(&self.table);
        let Some(entry) = table.entry(self.id) else { return };
        if entry.info.masked {
            return;
        }
        entry.tail.extend_from_slice(bytes);
        let over = entry.tail.len().saturating_sub(TAIL_BYTES);
        if over > 0 {
            let start = entry.tail[over - 1..].iter().position(|b| *b == b'\n').map_or(over, |at| over + at);
            entry.tail.drain(..start);
        }
    }

    /// Resolves when the job is killed; never otherwise.
    pub async fn killed(&self) {
        let mut seen = self.killed.clone();
        let asked = seen.wait_for(|k| *k).await.is_ok();
        if !asked {
            std::future::pending::<()>().await;
        }
    }

    /// Ends the job in `state` and sends it; a job that already ended keeps its state.
    pub fn finish(&self, state: JobState) {
        let info = {
            let mut table = lock(&self.table);
            let Some(entry) = table.entry(self.id) else { return };
            if entry.info.state != JobState::Running {
                return;
            }
            entry.info.state = state;
            entry.info.ended_ms = Some(now());
            let info = entry.info.clone();
            table.trim();
            info
        };
        announce(&self.table, &self.events, info);
    }
}

impl Drop for JobHandle {
    /// A command whose runner went away (a cancelled call) is not left running in the list.
    fn drop(&mut self) {
        self.finish(JobState::Killed);
    }
}
