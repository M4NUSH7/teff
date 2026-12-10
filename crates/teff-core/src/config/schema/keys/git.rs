//! `git` keys of the wave flow (22/03); the v0.1 `git` rows are in `workflow.rs`.

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.git.mode", ValueKind::Choice(&["simple", "waves"]), "Git flow: one branch per plan, or an integration branch per wave when the plan runs in waves").d_text("simple"),
        Key::workflow("workflow.git.isolation", ValueKind::Choice(&["shared", "worktree"]), "Whether units share the working tree or each gets a worktree").d_text("shared"),
        Key::workflow("workflow.git.worktree_dir", ValueKind::Text, "Directory of unit worktrees; a template").as_template().d_text("${library}/worktrees"),
        Key::workflow("workflow.git.integ_branch", ValueKind::Text, "Integration branch of a wave; a template").as_template().d_text("integ/${plan.id}-${wave.id}"),
        Key::workflow("workflow.git.unit_branch", ValueKind::Text, "Branch of a unit; a template").as_template().d_text("u/${wave.id}/${unit.id}"),
        Key::workflow("workflow.git.wave_tag", ValueKind::Text, "Tag set after a wave ships; a template, empty for no tag").as_template().d_text("wave-${plan.id}-${wave.id}"),
        Key::workflow("workflow.git.ship", ValueKind::Choice(&["merge-no-ff", "squash", "pr", "off"]), "How a finished wave reaches the base branch").d_text("merge-no-ff"),
        Key::workflow("workflow.git.ship_requires", ValueKind::Text, "Steps that must pass (or warn) before a wave ships: gate, review, ci").with_range("string[]").d_list(&["gate", "review", "ci"]),
        Key::workflow("workflow.git.sign_commits", ValueKind::Bool, "Sign commits and merges (-S)").d_bool(false).locked(Strict::Bool(true)),
    ]
}
