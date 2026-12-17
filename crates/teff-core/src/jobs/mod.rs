//! The shell jobs of a session: every command the user or an agent runs, its state and its output tail.

// The registry is declared here and filled by its own unit; its parts are not read yet.
#![allow(dead_code)]

use tokio::sync::mpsc::Sender;

use crate::protocol::{Event, JobId, JobInfo, JobOrigin, JobState};

/// What a command needs to be listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewJob {
    pub origin: JobOrigin,
    pub command: String,
    /// The command text and its output are kept from the list.
    pub masked: bool,
    pub background: bool,
}

/// The registry of the jobs of one process.
// [SOT:jobs:registry] Running and ended commands of a session, with their output tails.
pub struct Jobs {
    events: Sender<Event>,
}

impl Jobs {
    pub fn new(events: Sender<Event>) -> Self {
        Self { events }
    }

    /// Lists the command and sends its `Running` state.
    pub fn start(&self, _job: NewJob) -> JobHandle {
        JobHandle { id: JobId(0) }
    }

    pub fn list(&self) -> Vec<JobInfo> {
        Vec::new()
    }

    /// True when the job was running.
    pub fn kill(&self, _job: JobId) -> bool {
        false
    }

    /// The output tail and whether the job is over; `None` for an unknown or masked job.
    pub fn output(&self, _job: JobId) -> Option<(String, bool)> {
        None
    }

    /// Kills every running job with its process tree.
    pub async fn end_all(&self) {}
}

/// The running side of a job: the code that runs the command holds it.
pub struct JobHandle {
    id: JobId,
}

impl JobHandle {
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Adds output to the tail.
    pub fn push(&self, _bytes: &[u8]) {}

    /// Resolves when the job is killed; never otherwise.
    pub async fn killed(&self) {
        std::future::pending::<()>().await;
    }

    /// Ends the job in `state` and sends it.
    pub fn finish(&self, _state: JobState) {}
}
