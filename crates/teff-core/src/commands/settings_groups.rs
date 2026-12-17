//! The groups of the settings screen and the rows of each.

/// One row: the plain name and the registry key it changes (`workflow.effort.*` is the effort slider).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupRow {
    pub name: &'static str,
    pub key: &'static str,
}

/// One tab of the settings screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: &'static str,
    pub rows: &'static [GroupRow],
}

/// The key of the effort slider over the five `workflow.effort.*` keys.
pub const EFFORT: &str = "workflow.effort.*";

macro_rules! row {
    ($name:expr, $key:expr) => {
        GroupRow { name: $name, key: $key }
    };
}

// [SOT:settings:groups] The groups in tab order, each with its rows in screen order.
pub static GROUPS: &[Group] = &[
    Group {
        name: "Essentials",
        rows: &[
            row!("Lead model", "workflow.roles.default"),
            row!("Worker model", "workflow.roles.worker"),
            row!("Effort", EFFORT),
            row!("Model mix", "workflow.profile"),
            row!("Process", "workflow.preset"),
            row!("Commit", "workflow.git.commit"),
            row!("Run budget", "workflow.budget.session_usd"),
            row!("Memory", "memory.mode"),
            row!("Decisions", "judge.mode"),
            row!("Output style", "general.output_style"),
        ],
    },
    Group {
        name: "Models",
        rows: &[
            row!("Lead model", "workflow.roles.default"),
            row!("Worker model", "workflow.roles.worker"),
            row!("Planner model", "workflow.roles.orchestrator"),
            row!("Writer model", "workflow.roles.implementor"),
            row!("Reviewer model", "workflow.roles.reviewer"),
            row!("Helper model", "workflow.roles.utility"),
            row!("Effort", EFFORT),
            row!("Model mix", "workflow.profile"),
            row!("Subagents at once", "subagents.max"),
            row!("Decisions", "judge.mode"),
        ],
    },
    Group {
        name: "Work",
        rows: &[
            row!("Process", "workflow.preset"),
            row!("Plan before changing", "plan.enforce"),
            row!("Split large plans", "workflow.waves.enabled"),
            row!("Reviews", "workflow.review.when"),
            row!("Review with another model", "workflow.review.independent_model"),
            row!("Security scan", "workflow.checks.security.enabled"),
            row!("Tests at the end", "workflow.checks.test_at_end"),
            row!("Test command", "workflow.checks.test"),
            row!("Lint command", "workflow.checks.lint"),
            row!("Type check command", "workflow.checks.typecheck"),
        ],
    },
    Group {
        name: "Git",
        rows: &[
            row!("Let teff use git", "workflow.git.enabled"),
            row!("Commit", "workflow.git.commit"),
            row!("Push", "workflow.git.push"),
            row!("Base branch", "workflow.git.base"),
            row!("Branches", "workflow.git.mode"),
            row!("Unsaved changes", "workflow.git.dirty_tree"),
            row!("Merge finished work", "workflow.git.ship"),
        ],
    },
    Group {
        name: "Context",
        rows: &[
            row!("Memory", "memory.mode"),
            row!("Notes added per turn", "context.memory_budget"),
            row!("Save notes at the end", "memory.compile.session_end"),
            row!("Compact the context at", "context.compact_at"),
            row!("Prompt cache", "cache.enabled"),
            row!("Keep the cache for", "cache.ttl"),
            row!("Shorten shell output", "harness.rtk"),
            row!("Trim long output", "harness.cut"),
        ],
    },
    Group {
        name: "Screen",
        rows: &[
            row!("Output style", "general.output_style"),
            row!("Screen", "general.screen"),
            row!("Clear on start", "general.clear_on_start"),
            row!("Check for updates", "general.update_check"),
        ],
    },
];

/// The group named `name`, any case.
pub fn find(name: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.name.eq_ignore_ascii_case(name))
}
