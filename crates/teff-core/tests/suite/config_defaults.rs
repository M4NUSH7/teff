//! Defaults, the default files and the role fallbacks (plan sections 6 and 14, ADR 0001).

use crate::config_common;

use config_common::Env;
use teff_core::config::{
    Config, ModelRef, OutputStyle, PermissionMode, Role, TrustState, Workflow, write_defaults,
};

#[test]
fn config_defaults_equal_plan_section_14() {
    let c = Config::default();
    assert_eq!(c.general.output_style, OutputStyle::Efficient);
    assert!(c.general.update_check);
    assert_eq!(c.subagents.max, 3);
    assert!(c.providers.is_empty());
    assert_eq!(c.context.compact_at, 0.6);
    assert_eq!(c.context.memory_budget, 1500);
    assert_eq!(c.context.shell_output_max, 4000);
    assert_eq!(c.permissions.mode, PermissionMode::Manual);
    assert_eq!(
        c.permissions.deny,
        ["shell(rm -rf *)", "shell(git push --force*)"]
    );
    assert_eq!(c.permissions.ask, ["shell(*)", "write(*)", "edit(*)"]);
    assert_eq!(
        c.permissions.allow,
        [
            "read(*)",
            "search(*)",
            "shell(git status)",
            "shell(git diff*)"
        ]
    );
    let d = &c.routing.difficulty;
    assert_eq!(
        [
            d.files,
            d.lines,
            d.importers,
            d.new_dependency,
            d.risk_path,
            d.prior_failure
        ],
        [0.25, 0.20, 0.20, 0.15, 0.10, 0.10]
    );
    assert_eq!(
        d.risk_patterns,
        [
            "**/auth/**",
            "**/crypto/**",
            "**/migrations/**",
            "**/*.env*"
        ]
    );
    assert!(
        c.mcp.servers.is_empty(),
        "the example server is not a default"
    );
    assert!(c.hooks.is_empty(), "the example hook is not a default");
}

#[test]
fn workflow_defaults_equal_plan_section_6_with_empty_roles() {
    let w = Workflow::default();
    assert_eq!(w.version, 1);
    let r = &w.roles;
    for list in [
        &r.orchestrator,
        &r.implementor,
        &r.worker,
        &r.reviewer,
        &r.utility,
    ] {
        assert!(list.is_empty(), "ADR 0001: no role ships a model");
    }
    assert_eq!(
        [
            &w.effort.orchestrator,
            &w.effort.implementor,
            &w.effort.worker,
            &w.effort.reviewer,
            &w.effort.utility
        ],
        ["high", "medium", "low", "high", "low"]
    );
    assert_eq!(w.routing.worker_min_confidence, 0.85);
    assert_eq!(w.routing.worker_max_difficulty, 0.5);
    assert_eq!(w.gate.on_missing_plan, "direct");
    assert_eq!(
        (
            w.gate.pass,
            w.gate.fill,
            w.gate.max_fill_rounds,
            w.gate.max_replans
        ),
        (0.85, 0.75, 2, 2)
    );
    assert_eq!(w.subagents.max, 3);
    assert_eq!(w.review.when, "per_task");
    assert!(w.review.independent_model);
    assert_eq!(w.git.base, "main");
    assert!(w.git.enabled);
    assert_eq!(w.git.branch["feature"], "feat/{slug}");
    assert_eq!(w.git.branch["fix"], "fix/{slug}");
    assert_eq!(w.git.branch["refactor"], "refactor/{slug}");
    assert_eq!(w.git.on_base, ["docs", "chore"]);
    assert_eq!(w.git.commit, "per_task");
    assert_eq!(w.git.push, "ask");
    assert_eq!(w.git.protect, ["main"]);
    assert_eq!(w.git.dirty_tree, "ask");
    assert_eq!(w.output_style, OutputStyle::Efficient);
    assert_eq!(w.budget.session_usd, 5.0);
    assert_eq!(w.budget.on_limit, "pause");
    assert!(w.mcp.is_empty());
    // Proposed from the files at the root, never a shipped default.
    assert_eq!(w.checks.typecheck, None);
    assert_eq!(w.checks.test, None);
    assert_eq!(w.checks.lint, None);
}

#[test]
fn no_files_at_all_loads_the_defaults() {
    let env = Env::new();
    let (s, sources) = env.load();
    assert_eq!(s.config, Config::default());
    let mut w = s.workflow.clone();
    assert_eq!(w.agent_defs.keys().collect::<Vec<_>>(), ["scout", "scribe", "verifier"]);
    w.agent_defs.clear();
    assert_eq!(w, Workflow::default());
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.trust, TrustState::NotNeeded);
    assert!(s.instructions.global.is_none() && s.instructions.project.is_none());
    assert_eq!(sources.of("general.output_style"), "default");
}

#[test]
fn write_defaults_writes_only_missing_files() {
    let env = Env::new();
    let config = env.home.config_toml();
    let workflow = env.home.workflow_json();

    let written = write_defaults(&env.home).unwrap();
    assert_eq!(written, [config.clone(), workflow.clone()]);

    // A second call finds both and writes nothing.
    assert!(write_defaults(&env.home).unwrap().is_empty());

    // One missing file is written, the other is left byte for byte.
    std::fs::write(&config, "# mine\n[general]\nupdate_check = false\n").unwrap();
    std::fs::remove_file(&workflow).unwrap();
    let written = write_defaults(&env.home).unwrap();
    assert_eq!(written, [workflow]);
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "# mine\n[general]\nupdate_check = false\n"
    );
}

#[test]
fn written_defaults_load_without_warnings_and_equal_the_defaults() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let (s, sources) = env.load();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.config, Config::default());
    let mut w = s.workflow.clone();
    assert_eq!(w.agent_defs.keys().collect::<Vec<_>>(), ["scout", "scribe", "verifier"]);
    w.agent_defs.clear();
    assert_eq!(w, Workflow::default());
    // Set by the file, not by the built-in default.
    assert_eq!(
        sources.of("general.output_style"),
        env.home.config_toml().display().to_string()
    );
    assert_eq!(
        sources.of("workflow.gate.pass"),
        env.home.workflow_json().display().to_string()
    );
}

#[test]
fn models_for_applies_both_fallbacks() {
    let mut w = Workflow::default();
    w.roles.implementor = vec!["fixture/impl".parse().unwrap()];
    w.roles.worker = vec!["fixture/work".parse().unwrap()];

    // orchestrator empty -> implementor, utility empty -> worker.
    assert_eq!(
        w.models_for(Role::Orchestrator).unwrap(),
        w.roles.implementor
    );
    assert_eq!(w.models_for(Role::Utility).unwrap(), w.roles.worker);

    // A role that is set wins over its fallback.
    w.roles.orchestrator = vec!["fixture/orch".parse().unwrap()];
    w.roles.utility = vec!["fixture/util".parse().unwrap()];
    assert_eq!(w.models_for(Role::Orchestrator).unwrap()[0].model, "orch");
    assert_eq!(w.models_for(Role::Utility).unwrap()[0].model, "util");

    // The fallback is one way: implementor and worker never borrow.
    let mut w = Workflow::default();
    w.roles.orchestrator = vec!["fixture/orch".parse().unwrap()];
    w.roles.utility = vec!["fixture/util".parse().unwrap()];
    assert!(w.models_for(Role::Implementor).is_err());
    assert!(w.models_for(Role::Worker).is_err());
}

#[test]
fn models_for_with_nothing_set_names_the_role_and_the_model_command() {
    let w = Workflow::default();
    for role in [
        Role::Orchestrator,
        Role::Implementor,
        Role::Worker,
        Role::Reviewer,
        Role::Utility,
    ] {
        let err = w.models_for(role).unwrap_err();
        assert_eq!(err.role, role);
        assert_eq!(
            err.hint,
            format!(
                "no model is set for the {} role and no default model; set one with /model default",
                role.as_str()
            )
        );
        assert_eq!(err.to_string(), err.hint);
    }
}

#[test]
fn every_role_inherits_the_default_model() {
    let mut w = Workflow::default();
    w.roles.default = vec!["fixture/dflt".parse().unwrap()];
    for role in [
        Role::Orchestrator,
        Role::Implementor,
        Role::Worker,
        Role::Reviewer,
        Role::Utility,
    ] {
        assert_eq!(w.models_for(role).unwrap()[0].model, "dflt", "{role}");
    }
}

#[test]
fn the_fallback_chain_per_role() {
    let model = |w: &Workflow, r: Role| w.models_for(r).unwrap()[0].model.clone();
    let mut w = Workflow::default();
    w.roles.default = vec!["fixture/dflt".parse().unwrap()];
    w.roles.implementor = vec!["fixture/impl".parse().unwrap()];
    w.roles.worker = vec!["fixture/work".parse().unwrap()];
    // orchestrator -> implementor before default; utility -> worker before default.
    assert_eq!(model(&w, Role::Orchestrator), "impl");
    assert_eq!(model(&w, Role::Utility), "work");
    assert_eq!(model(&w, Role::Reviewer), "dflt");
    w.roles.orchestrator = vec!["fixture/orch".parse().unwrap()];
    w.roles.utility = vec!["fixture/util".parse().unwrap()];
    w.roles.reviewer = vec!["fixture/rev".parse().unwrap()];
    assert_eq!(model(&w, Role::Orchestrator), "orch");
    assert_eq!(model(&w, Role::Utility), "util");
    assert_eq!(model(&w, Role::Reviewer), "rev");
    // implementor and worker never borrow from orchestrator or utility, only from default.
    let mut w = Workflow::default();
    w.roles.orchestrator = vec!["fixture/orch".parse().unwrap()];
    w.roles.utility = vec!["fixture/util".parse().unwrap()];
    w.roles.default = vec!["fixture/dflt".parse().unwrap()];
    assert_eq!(model(&w, Role::Implementor), "dflt");
    assert_eq!(model(&w, Role::Worker), "dflt");
}

#[test]
fn model_ref_splits_on_the_first_slash_only() {
    let m: ModelRef = "openrouter/vendor/model".parse().unwrap();
    assert_eq!(m.provider, "openrouter");
    assert_eq!(m.model, "vendor/model");
    assert_eq!(m.to_string(), "openrouter/vendor/model");

    let m: ModelRef = "fixture/plain".parse().unwrap();
    assert_eq!(
        (m.provider.as_str(), m.model.as_str()),
        ("fixture", "plain")
    );

    for bad in ["nomodel", "/model", "provider/", ""] {
        assert!(bad.parse::<ModelRef>().is_err(), "`{bad}` must not parse");
    }
}

#[test]
fn model_ref_round_trips_through_workflow_json() {
    let env = Env::new();
    env.write_home(
        "workflow.json",
        r#"{"version":1,"roles":{"worker":["openrouter/vendor/model"]}}"#,
    );
    let (s, _) = env.load();
    let m = &s.workflow.models_for(Role::Worker).unwrap()[0];
    assert_eq!(
        (m.provider.as_str(), m.model.as_str()),
        ("openrouter", "vendor/model")
    );
}
