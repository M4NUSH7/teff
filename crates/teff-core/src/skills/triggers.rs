//! Skills loaded by rule: the files a session touched and its current stage pick the auto skills to load at a turn start.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use futures_util::future::BoxFuture;

use super::{Invocation, Skills};
use crate::agents::Access;
use crate::engine::Shared;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::SessionId;

/// The touched paths, the stage and the triggers already served, for one session.
#[derive(Default)]
struct Session {
    paths: BTreeSet<String>,
    stage: String,
    served: BTreeSet<String>,
    served_stage: Option<String>,
}

// [SOT:skills:trigger] The touched paths and the stage of each session, and the skills they make due.
#[derive(Default)]
pub struct SkillTriggers {
    sessions: Mutex<HashMap<String, Session>>,
}

impl SkillTriggers {
    pub fn new() -> Self {
        SkillTriggers::default()
    }

    /// The enabled auto skills a touched path or the stage makes due, in name order, minus those already served.
    pub fn due(&self, session: &SessionId, skills: &Skills) -> Vec<String> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let Some(state) = sessions.get_mut(&session.0) else { return Vec::new() };
        let stage_open = !state.stage.is_empty() && state.served_stage.as_deref() != Some(state.stage.as_str());
        let mut due = Vec::new();
        let mut hits: Vec<(String, String)> = Vec::new();
        let mut stage_hit = false;
        for skill in skills.enabled() {
            if skill.invocation != Invocation::Auto {
                continue;
            }
            let access = Access { write: skill.paths.clone(), ..Access::default() };
            let mut hit = false;
            for path in &state.paths {
                if state.served.contains(&key(&skill.name, path)) || !access.allows_write(path) {
                    continue;
                }
                hit = true;
                hits.push((skill.name.clone(), path.clone()));
            }
            let by_stage = stage_open && skill.stages.iter().any(|s| *s == state.stage);
            if hit || by_stage {
                stage_hit |= by_stage;
                due.push(skill.name.clone());
            }
        }
        for (name, path) in hits {
            state.served.insert(key(&name, &path));
        }
        if stage_hit {
            state.served_stage = Some(state.stage.clone());
        }
        due
    }

    fn note_stage(&self, session: &SessionId, stage: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let state = sessions.entry(session.0.clone()).or_default();
        if state.stage != stage {
            state.stage = stage.to_string();
            state.served_stage = None;
        }
    }
}

impl Hook for SkillTriggers {
    fn name(&self) -> &str {
        "skill-triggers"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(kind, HookKind::PostTool | HookKind::SessionEnd)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            match ev {
                HookEvent::PostTool { session, paths, .. } => {
                    let state = sessions.entry(session.0.clone()).or_default();
                    for path in paths {
                        state.paths.insert(path.replace('\\', "/"));
                    }
                }
                HookEvent::SessionEnd { session } => {
                    sessions.remove(&session.0);
                }
                _ => {}
            }
            HookReply::default()
        })
    }
}

/// A served trigger key: the skill and the path or stage it was served for.
fn key(skill: &str, trigger: &str) -> String {
    format!("{skill}\u{0}{trigger}")
}

/// Records `stage` as the current one of `session`; nothing happens when no triggers are registered.
pub fn set_stage(shared: &Shared, session: &SessionId, stage: &str) {
    if let Some(triggers) = shared.get::<SkillTriggers>() {
        triggers.note_stage(session, stage);
    }
}