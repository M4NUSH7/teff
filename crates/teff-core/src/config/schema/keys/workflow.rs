//! `workflow.toml` keys carried over from `workflow.json`: roles to budget, with git and the agent mailbox.

use super::super::{Key, Strict};
use crate::config::rules::{EFFORT, RATIO, STYLES, SUBAGENTS, ValueKind};
use crate::config::workflow::DIFF_IGNORE;

const ENFORCE_LEVELS: ValueKind = ValueKind::Choice(&["off", "warn", "block"]);
const TOKENS: ValueKind = ValueKind::Int { min: 0, max: 1_000_000 };

pub fn rows() -> Vec<Key> {
    let mut rows = Vec::new();
    rows.extend(roles());
    rows.extend(output());
    rows.extend(routing_gate());
    rows.extend(review_checks());
    rows.extend(git());
    rows.extend(agents_budget());
    rows
}

fn roles() -> Vec<Key> {
    let mut rows = vec![
        Key::workflow("workflow.profile", ValueKind::Choice(&["economy", "balanced", "quality"]), "Which roles use the lead model and which the worker model; never a model name").d_text("balanced"),
    ];
    for (path, doc) in [
        ("workflow.roles.orchestrator", "Models of the orchestrator, first to last"),
        ("workflow.roles.implementor", "Models of the implementor"),
        ("workflow.roles.worker", "Models of the worker"),
        ("workflow.roles.reviewer", "Models of the reviewer"),
        ("workflow.roles.utility", "Models of the utility agent"),
        ("workflow.roles.judge", "Remote decisions providers for the typed judge; never falls back to default"),
        ("workflow.roles.default", "Models of every role without a list of its own"),
    ] {
        rows.push(Key::workflow(path, ValueKind::ModelList, doc).d_list(&[]));
    }
    for (path, default, doc) in [
        ("workflow.effort.orchestrator", "high", "Reasoning effort of the orchestrator"),
        ("workflow.effort.implementor", "medium", "Reasoning effort of the implementor"),
        ("workflow.effort.worker", "low", "Reasoning effort of the worker"),
        ("workflow.effort.reviewer", "high", "Reasoning effort of the reviewer"),
        ("workflow.effort.utility", "low", "Reasoning effort of the utility agent"),
    ] {
        rows.push(Key::workflow(path, EFFORT, doc).d_text(default));
    }
    rows
}

fn output() -> Vec<Key> {
    let mut rows = vec![
        Key::workflow("workflow.output.narration", ValueKind::Choice(&["strip", "keep"]), "Whether narration between tool calls is dropped from history").d_text("strip"),
        Key::workflow("workflow.output.narration_chars", ValueKind::Int { min: 0, max: 100_000 }, "Characters of narration kept when it is stripped").d_int(600),
    ];
    for (path, default, doc) in [
        ("workflow.output.max_output.orchestrator", 8192, "Output token cap of the orchestrator; 0 = none"),
        ("workflow.output.max_output.implementor", 0, "Output token cap of the implementor; 0 = none"),
        ("workflow.output.max_output.worker", 8192, "Output token cap of the worker; 0 = none"),
        ("workflow.output.max_output.reviewer", 4096, "Output token cap of the reviewer; 0 = none"),
        ("workflow.output.max_output.utility", 1024, "Output token cap of the utility agent; 0 = none"),
    ] {
        rows.push(Key::workflow(path, TOKENS, doc).d_int(default));
    }
    rows.push(Key::workflow("workflow.output.continue_max", ValueKind::Int { min: 0, max: 10 }, "Continuations after a reply is cut at its cap").d_int(3).locked(Strict::Lower));
    rows.push(Key::workflow("workflow.output_style", STYLES, "How terse the replies are; nothing reads it, general.output_style applies").d_text("efficient"));
    rows
}

fn routing_gate() -> Vec<Key> {
    vec![
        Key::workflow("workflow.routing.worker_min_confidence", RATIO, "Lowest judge confidence at which the worker takes a task").d_float(0.85).locked(Strict::Higher),
        Key::workflow("workflow.routing.worker_max_difficulty", RATIO, "Highest difficulty the worker takes").d_float(0.5).locked(Strict::Lower),
        Key::workflow("workflow.gate.pass", RATIO, "Score at which the gate passes").d_float(0.85).locked(Strict::Higher),
        Key::workflow("workflow.gate.fill", RATIO, "Score at which the gate asks for a fill instead of failing").d_float(0.75).locked(Strict::Higher),
        Key::workflow("workflow.gate.max_fill_rounds", ValueKind::Int { min: 0, max: 10 }, "Fill rounds before the gate fails").d_int(2),
        Key::workflow("workflow.gate.max_replans", ValueKind::Int { min: 0, max: 10 }, "Replans before the gate fails").d_int(2),
        Key::workflow("workflow.gate.on_missing_plan", ValueKind::Choice(&["direct", "fail"]), "What the gate does when a turn has no plan").d_text("direct"),
        Key::workflow("workflow.subagents.max", SUBAGENTS, "Most subagents running at once; config.toml sets it until a workflow does").d_int(3).locked(Strict::Lower),
    ]
}

fn review_checks() -> Vec<Key> {
    vec![
        Key::workflow("workflow.review.when", ValueKind::Choice(&["per_task", "per_wave", "per_plan", "off"]), "When the reviewer runs").d_text("per_task"),
        Key::workflow("workflow.review.independent_model", ValueKind::Bool, "The reviewer uses a model other than the author's").d_bool(true).locked(Strict::Bool(true)),
        Key::workflow("workflow.review.diff_check", ENFORCE_LEVELS, "Files the diff shows changed without a recorded edit").d_text("warn").enforced(),
        Key::workflow("workflow.review.diff_ignore", ValueKind::Text, "Globs the diff check leaves out").with_range("glob[]").d_list(&DIFF_IGNORE),
        Key::workflow("workflow.checks.typecheck", ValueKind::Text, "Typecheck command of the hard gate").as_template().trusted(),
        Key::workflow("workflow.checks.test", ValueKind::Text, "Test command of the hard gate").as_template().trusted(),
        Key::workflow("workflow.checks.lint", ValueKind::Text, "Lint command of the hard gate").as_template().trusted(),
        Key::workflow("workflow.checks.test_at_end", ValueKind::Choice(&["affected", "full", "off"]), "Tests the review gate runs after a plan's last task").d_text("affected").trusted(),
        Key::workflow("workflow.checks.security.enabled", ValueKind::Bool, "Run the review gate's security scan").d_bool(true).locked(Strict::Bool(true)).trusted(),
        Key::workflow("workflow.checks.security.disable", ValueKind::Text, "Built-in rule ids to leave out").with_range("string[]").d_list(&[]).locked(Strict::Subset).trusted(),
        Key::workflow("workflow.checks.security.external", ValueKind::Bool, "Run installed external scanners").d_bool(true).locked(Strict::Bool(true)).trusted(),
        Key::workflow("workflow.checks.security.opengrep_rules", ValueKind::Text, "Rule paths handed to the external scanner, which runs only when any are set").with_range("string[]").d_list(&[]).trusted(),
    ]
}

fn git() -> Vec<Key> {
    let mut rows = vec![
        Key::workflow("workflow.git.enabled", ValueKind::Bool, "Branches, commits and pushes by teff").d_bool(true),
        Key::workflow("workflow.git.base", ValueKind::Text, "Base branch").d_text("main"),
        Key::workflow("workflow.git.branch.feature", ValueKind::Text, "Branch name for a feature; {slug} is filled in, not a template").d_text("feat/{slug}"),
        Key::workflow("workflow.git.branch.fix", ValueKind::Text, "Branch name for a fix; {slug} is filled in, not a template").d_text("fix/{slug}"),
        Key::workflow("workflow.git.branch.refactor", ValueKind::Text, "Branch name for a refactor; {slug} is filled in, not a template").d_text("refactor/{slug}"),
        Key::workflow("workflow.git.branch.*", ValueKind::Text, "Branch name for another kind; {slug} is filled in, not a template"),
        Key::workflow("workflow.git.on_base", ValueKind::Text, "Kinds committed on the base branch").with_range("string[]").d_list(&["docs", "chore"]),
        Key::workflow("workflow.git.commit", ValueKind::Choice(&["per_task", "per_plan", "manual"]), "When teff commits").d_text("per_task"),
        Key::workflow("workflow.git.push", ValueKind::Choice(&["never", "ask", "auto"]), "Whether teff pushes").d_text("ask"),
        Key::workflow("workflow.git.protect", ValueKind::Text, "Branches never committed to directly").with_range("string[]").d_list(&["main"]),
        Key::workflow("workflow.git.dirty_tree", ValueKind::Choice(&["ask", "stash", "continue"]), "What to do with uncommitted changes before a branch switch").d_text("ask"),
    ];
    for (path, default, doc) in [
        ("workflow.git.push_kinds.unit", false, "Push unit branches"),
        ("workflow.git.push_kinds.base", false, "Push wave base branches"),
        ("workflow.git.push_kinds.integ", false, "Push integration branches"),
        ("workflow.git.push_kinds.main", true, "Push the main branch"),
        ("workflow.git.push_kinds.tags", true, "Push tags"),
    ] {
        rows.push(Key::workflow(path, ValueKind::Bool, doc).d_bool(default));
    }
    for (path, default, doc) in [
        ("workflow.git.kinds.unit", &["feat/*", "fix/*", "refactor/*", "docs/*", "chore/*", "u/*"][..], "Branch globs of the unit kind"),
        ("workflow.git.kinds.base", &["wave/*"][..], "Branch globs of the base kind"),
        ("workflow.git.kinds.integ", &["integ/*"][..], "Branch globs of the integration kind"),
    ] {
        rows.push(Key::workflow(path, ValueKind::Text, doc).with_range("glob[]").d_list(default));
    }
    for (path, default, doc) in [
        ("workflow.git.prune.unit", "after_wave_merge", "When unit branches are pruned"),
        ("workflow.git.prune.base", "after_main_merge", "When base branches are pruned"),
        ("workflow.git.prune.integ", "after_main_merge", "When integration branches are pruned"),
    ] {
        rows.push(Key::workflow(path, ValueKind::Choice(&["after_wave_merge", "after_main_merge", "never"]), doc).d_text(default));
    }
    rows.push(Key::workflow("workflow.git.protect_default", ValueKind::Bool, "Protect the repository's default branch as well").d_bool(false).locked(Strict::Bool(true)));
    rows
}

fn agents_budget() -> Vec<Key> {
    vec![
        Key::workflow("workflow.agents.message_timeout_s", ValueKind::Int { min: 0, max: 3600 }, "Seconds a blocking message waits for an answer; 0 applies the default at once").d_int(120),
        Key::workflow("workflow.agents.max_messages_per_agent", ValueKind::Int { min: 1, max: 100 }, "Messages one agent may post in a session").d_int(12).locked(Strict::Lower),
        Key::workflow("workflow.agents.max_deviations_per_agent", ValueKind::Int { min: 0, max: 50 }, "Deviations one agent may raise in a session").d_int(6).locked(Strict::Lower),
        Key::workflow("workflow.agents.deviation_judge", ValueKind::Bool, "Ask the judge before escalating a deviation").d_bool(true),
        Key::workflow("workflow.agents.deviation_auto_allow", ValueKind::Choice(&["remote", "any", "never"]), "Which judge tier may allow a deviation alone").d_text("remote"),
        Key::workflow("workflow.agents.audit", ValueKind::Bool, "Record agent messages in the audit trail").d_bool(true).locked(Strict::Bool(true)),
        Key::workflow("workflow.agents.digest_max", ValueKind::Int { min: 1, max: 20 }, "Open messages listed in the orchestrator digest").d_int(5),
        Key::workflow("workflow.budget.session_usd", ValueKind::Float { min: 0.0, max: 10_000.0 }, "Spend at which a session stops").d_float(5.0).locked(Strict::Lower),
        Key::workflow("workflow.budget.on_limit", ValueKind::Choice(&["pause"]), "What happens at the limit").d_text("pause"),
        Key::workflow("workflow.budget.unpriced", ValueKind::Choice(&["warn", "block"]), "A model call with no catalogue price and no reported cost").d_text("warn").enforced(),
    ]
}
