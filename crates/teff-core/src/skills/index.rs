//! The skill index in the cached prefix: one line per enabled skill, name and hook.

use super::{SkillSet, Skills};
use crate::context::{PrefixPart, PrefixSlot, SessionInfo};

pub const INDEX_HEADER: &str = "skills (invoke with the skill tool):";

impl Skills {
    /// The prefix block: the header, then `{name}: {hook}` per enabled skill in name order.
    /// Empty when no skill is enabled.
    pub fn index(&self) -> String {
        let mut lines = self.enabled().map(|s| format!("{}: {}", s.name, s.hook)).peekable();
        if lines.peek().is_none() {
            return String::new();
        }
        std::iter::once(INDEX_HEADER.to_string()).chain(lines).collect::<Vec<_>>().join("\n")
    }

    // [SOT:skills:agent-index] The index of only the enabled skills in `names`, in the listed order; empty when none remain.
    pub fn index_of(&self, names: &[String]) -> String {
        let lines: Vec<String> = names.iter().filter_map(|n| self.get(n)).map(|s| format!("{}: {}", s.name, s.hook)).collect();
        if lines.is_empty() {
            return String::new();
        }
        format!("{INDEX_HEADER}\n{}", lines.join("\n"))
    }
}

/// Block 3, order 10. Stable for the session: toggling a skill applies at the next session.
pub struct IndexPart {
    skills: SkillSet,
}

impl IndexPart {
    pub fn new(skills: impl Into<SkillSet>) -> Self {
        IndexPart { skills: skills.into() }
    }
}

impl PrefixPart for IndexPart {
    fn slot(&self) -> PrefixSlot {
        PrefixSlot::Session
    }

    fn order(&self) -> u16 {
        10
    }

    fn render(&self, s: &SessionInfo) -> Option<String> {
        if !s.settings.config.harness.prompt.skills_index {
            return None;
        }
        Some(self.skills.get().index()).filter(|t| !t.is_empty())
    }
}
