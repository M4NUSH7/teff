//! The user's own input, as the engine saw it at the `Op` boundary.

use std::sync::Mutex;

const MAX_CHARS: usize = 8_000;
const MAX_SESSIONS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Prompt,
    OverrideCommand,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInput {
    pub seq: u64,
    pub kind: InputKind,
    pub text: String,
    pub session: String,
    pub at_ms: i64,
}

#[derive(Default)]
struct Inner {
    next: u64,
    entries: Vec<UserInput>,
}

// [SOT:perm:override-log] Only the engine's Op boundary and /override write this log; the writers are pub(crate).
#[derive(Default)]
pub struct UserInputLog {
    inner: Mutex<Inner>,
}

impl UserInputLog {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn push(&self, session: &str, kind: InputKind, text: &str, replace: bool) {
        let mut inner = self.lock();
        if replace {
            inner.entries.retain(|e| e.session != session);
        }
        inner.next += 1;
        let entry = UserInput {
            seq: inner.next,
            kind,
            text: text.chars().take(MAX_CHARS).collect(),
            session: session.to_string(),
            at_ms: teff_store::now_ms(),
        };
        inner.entries.push(entry);
        // Keep the 20 most recently active sessions.
        let mut sessions: Vec<String> = Vec::new();
        for e in inner.entries.iter().rev() {
            if !sessions.contains(&e.session) {
                sessions.push(e.session.clone());
            }
        }
        if sessions.len() > MAX_SESSIONS {
            sessions.truncate(MAX_SESSIONS);
            inner.entries.retain(|e| sessions.contains(&e.session));
        }
    }

    /// Starts the session's new turn; its earlier entries leave `current_turn`.
    #[allow(dead_code)] // the engine's Op boundary calls this from phase 13 unit 04
    pub(crate) fn record_prompt(&self, session: &str, text: &str) {
        self.push(session, InputKind::Prompt, text, true);
    }

    pub(crate) fn record_override_text(&self, session: &str, text: &str) {
        self.push(session, InputKind::OverrideCommand, text, false);
    }

    /// The session's latest prompt plus its override texts after it; `None`: the latest session overall.
    pub fn current_turn(&self, session: Option<&str>) -> Vec<UserInput> {
        let Some(session) = session.map(str::to_string).or_else(|| self.last_session()) else {
            return vec![];
        };
        let inner = self.lock();
        let own: Vec<&UserInput> = inner.entries.iter().filter(|e| e.session == session).collect();
        let start = own.iter().rposition(|e| e.kind == InputKind::Prompt).unwrap_or(0);
        own[start..].iter().map(|e| (*e).clone()).collect()
    }

    pub fn last_session(&self) -> Option<String> {
        self.lock().entries.iter().max_by_key(|e| e.seq).map(|e| e.session.clone())
    }
}

/// Stand-ins for the engine's own record calls, so tests outside this crate can fill the log.
#[cfg(any(test, feature = "testing"))]
impl UserInputLog {
    pub fn record_prompt_for_test(&self, session: &str, text: &str) {
        self.record_prompt(session, text);
    }

    pub fn record_override_text_for_test(&self, session: &str, text: &str) {
        self.record_override_text(session, text);
    }
}
