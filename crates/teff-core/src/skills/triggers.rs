//! Skills loaded by rule: the files a session touched and its current stage pick the auto skills to load at a turn start.

use futures_util::future::BoxFuture;

use super::Skills;
use crate::engine::Shared;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::SessionId;

// [SOT:skills:trigger] The touched paths and the stage of each session, and the skills they make due.
#[derive(Default)]
pub struct SkillTriggers;

impl SkillTriggers {
    pub fn new() -> Self {
        SkillTriggers
    }

    /// The enabled auto skills a touched path or the stage makes due, in name order, minus those already served.
    pub fn due(&self, session: &SessionId, skills: &Skills) -> Vec<String> {
        let _ = (session, skills);
        unimplemented!()
    }
}

impl Hook for SkillTriggers {
    fn name(&self) -> &str {
        "skill-triggers"
    }

    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        let _ = (kind, tool);
        unimplemented!()
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        let _ = ev;
        unimplemented!()
    }
}

/// Records `stage` as the current one of `session`; nothing happens when no triggers are registered.
pub fn set_stage(shared: &Shared, session: &SessionId, stage: &str) {
    let _ = (shared, session, stage);
    unimplemented!()
}
