//! Agents defined in `workflow.toml` (21/02): built-ins equal v0.1, the ceiling clamp per base,
//! trust for project widening, `may_spawn`, the schema rows, per-agent models and the id prefix.

use crate::config_common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use config_common::Env;
use serde_json::{Value, json};
use teff_core::agents::{self, Access, AgentError, Base, EffectiveAgent, Network};
use teff_core::config::schema::{ConfigFile, Registry};
use teff_core::config::{self, Settings, is_trusted_surface};
use teff_core::models::{AgentModels, Models, RoleModels};
use teff_core::protocol::Role;
use teff_core::subagents::display::{initial_of, register_prefix};
use teff_core::testing::ScriptedProvider;
use teff_core::tool::{AgentInfo, ToolProvider};
use teff_core::tools::BuiltinTools;
use teff_provider::{Effort, Provider, Secret};

const SIX: [&str; 6] = ["orchestrator", "implementor", "worker", "explore", "reviewer", "utility"];

fn plain() -> Settings {
    Env::new().load().0
}

/// Default settings with one `[agents.<name>]` table set directly.
fn with_def(name: &str, table: Value) -> Settings {
    let mut s = plain();
    s.workflow.agent_defs.insert(name.to_string(), table);
    s
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn invalid(result: Result<EffectiveAgent, AgentError>) -> String {
    match result {
        Err(AgentError::Invalid { message, .. }) => message,
        other => panic!("expected an invalid entry, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------
// Built-in entries are v0.1

#[test]
fn with_no_table_every_built_in_resolves_to_its_code_default() {
    let s = plain();
    for name in SIX {
        let built = agents::builtin(name).unwrap_or_else(|| panic!("no built-in {name}"));
        assert_eq!(agents::resolve(name, &s).unwrap(), built, "{name}");
        assert_eq!(built.name, name);
        assert_eq!(built.base.name(), name);
    }
    assert!(agents::builtin("judge").is_none() && agents::builtin("docs-writer").is_none());
    assert!(matches!(agents::resolve("judge", &s), Err(AgentError::Unknown(_))));
    assert!(matches!(agents::resolve("nobody", &s), Err(AgentError::Unknown(n)) if n == "nobody"));
}

fn provider_tools(role: Role, depth: u8, writes: bool, checks: &[String]) -> Vec<String> {
    let provider = BuiltinTools::new("home".into(), "rtk".into(), checks.to_vec());
    provider.tools(&AgentInfo { role, depth, writes, mcp: Vec::new(), skills: None }).iter().map(|t| t.def().name.clone()).collect()
}

#[test]
fn built_in_tool_sets_are_the_ones_the_tool_provider_gives_each_role() {
    let env = Env::new();
    env.global_toml("version = 2\n[checks]\ntypecheck = \"cargo check\"\ntest = \"cargo test\"\n");
    let s = env.load().0;
    let checks = names(&["cargo check", "cargo test"]);
    let tools = |name: &str| agents::resolve(name, &s).unwrap().access.tools;
    assert_eq!(tools("explore"), provider_tools(Role::Worker, 1, false, &checks));
    assert_eq!(tools("worker"), provider_tools(Role::Worker, 1, true, &checks));
    assert_eq!(tools("implementor"), provider_tools(Role::Implementor, 1, true, &checks));
    assert_eq!(tools("reviewer"), provider_tools(Role::Reviewer, 1, false, &checks));
    assert_eq!(agents::resolve("reviewer", &s).unwrap().access.exec, checks, "the check shell runs the configured checks");
    // The orchestrator has every tool: the five built-ins are inside its "*".
    assert_eq!(tools("orchestrator"), ["*"]);
    assert_eq!(provider_tools(Role::Orchestrator, 0, true, &checks), ["read", "search", "edit", "write", "shell"]);
    assert!(tools("utility").is_empty());
}

#[test]
fn built_in_models_effort_mcp_and_skills_come_from_the_v1_settings() {
    let env = Env::new();
    env.global_toml(
        "version = 2\n[agents.worker]\nmodels = [\"p/w\"]\nmcp = [\"docs\"]\n[agents.reviewer]\nmodels = [\"p/r\"]\n[agents.default]\nmodels = [\"p/d\"]\n",
    );
    let s = env.load().0;
    let models = |name: &str| -> Vec<String> { agents::resolve(name, &s).unwrap().models.iter().map(ToString::to_string).collect() };
    assert_eq!(models("worker"), ["p/w"]);
    assert_eq!(models("explore"), ["p/w"], "an explorer answers from the worker list");
    assert_eq!(models("reviewer"), ["p/r"]);
    assert_eq!(models("implementor"), ["p/d"]);
    assert_eq!(models("orchestrator"), ["p/d"]);
    assert_eq!(models("utility"), ["p/w"], "utility falls back to the worker list");
    for (name, effort) in [("orchestrator", "high"), ("implementor", "medium"), ("worker", "low"), ("explore", "low"), ("reviewer", "high"), ("utility", "low")] {
        assert_eq!(agents::resolve(name, &s).unwrap().effort, effort, "{name}");
    }
    assert_eq!(agents::resolve("worker", &s).unwrap().access.mcp, ["docs"]);
    assert_eq!(agents::resolve("explore", &s).unwrap().access.mcp, ["docs"], "an explorer sees the worker's servers");
    assert!(agents::resolve("implementor", &s).unwrap().access.mcp.is_empty());
    for name in SIX {
        assert!(agents::resolve(name, &s).unwrap().skills.is_empty(), "{name} preloads nothing in v0.1");
    }
    assert!(agents::check(&s).is_empty(), "built-in entries raise no warning");
}

#[test]
fn a_built_in_can_be_overridden_key_by_key_but_not_rebased() {
    let s = with_def("worker", json!({"description": "Edits docs", "max_turns": 20, "effort": "high"}));
    let w = agents::resolve("worker", &s).unwrap();
    assert_eq!((w.description.as_str(), w.max_turns, w.effort.as_str()), ("Edits docs", 20, "high"));
    assert_eq!(w.access.tools, ["read", "search", "edit", "write"], "the keys not set keep their defaults");
    let s = with_def("worker", json!({"base": "reviewer"}));
    assert!(invalid(agents::resolve("worker", &s)).contains("cannot change"));
    assert!(agents::resolve("worker", &with_def("worker", json!({"base": "worker"}))).is_ok());
}

// ---------------------------------------------------------------------------------------
// The ceiling clamp, one test per base

/// A new agent over `base` that asks for everything at once.
fn greedy(base: &str) -> (EffectiveAgent, Vec<String>) {
    let s = with_def(
        "wide",
        json!({
            "base": base,
            "tools": ["read", "search", "edit", "write", "shell", "spawn", "bogus"],
            "read": ["**"],
            "write": ["**", "src/**"],
            "exec": ["make test", "rm -rf *"],
            "network": ["example.com"],
            "mcp": ["docs"],
        }),
    );
    agents::resolve_checked("wide", &s).unwrap()
}

fn covered(ceiling: &[String], item: &str) -> bool {
    ceiling.iter().any(|c| c == "*" || c == "**" || c == item)
}

/// Every list of `a` lies inside the ceiling of its base.
fn assert_within_ceiling(a: &EffectiveAgent) {
    let ceil = agents::ceiling(a.base);
    for (key, got, allowed) in [
        ("tools", &a.access.tools, &ceil.tools),
        ("read", &a.access.read, &ceil.read),
        ("write", &a.access.write, &ceil.write),
        ("exec", &a.access.exec, &ceil.exec),
        ("mcp", &a.access.mcp, &ceil.mcp),
    ] {
        for item in got {
            assert!(covered(allowed, item), "{} {key}: `{item}` is above the ceiling {allowed:?}", a.base.name());
        }
    }
    match (&a.access.network, &ceil.network) {
        (Network::Off, _) => {}
        (_, Network::Off) => panic!("{} has network above an off ceiling", a.base.name()),
        (Network::Hosts(h), Network::Hosts(c)) => h.iter().for_each(|x| assert!(covered(c, x))),
        _ => {}
    }
}

#[test]
fn clamp_orchestrator_keeps_everything_it_asks_for() {
    let (a, notes) = greedy("orchestrator");
    assert_within_ceiling(&a);
    assert_eq!(a.access.tools, ["read", "search", "edit", "write", "shell", "spawn", "bogus"]);
    assert_eq!(a.access.network, Network::Hosts(names(&["example.com"])));
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn clamp_implementor_and_worker_get_no_shell_and_no_spawn_but_exec_patterns() {
    for base in ["implementor", "worker"] {
        let (a, notes) = greedy(base);
        assert_within_ceiling(&a);
        assert_eq!(a.access.tools, ["read", "search", "edit", "write"], "{base}");
        assert_eq!(a.access.exec, ["make test", "rm -rf *"], "{base}: exec patterns are allowed for a writer");
        assert_eq!(a.access.write, ["**", "src/**"], "{base}");
        let line = notes.iter().find(|n| n.starts_with("agents.wide.tools:")).unwrap_or_else(|| panic!("{notes:?}"));
        assert!(line.contains("shell") && line.contains("spawn") && line.contains("bogus") && line.contains(base), "{line}");
    }
}

#[test]
fn clamp_explore_reads_and_searches_only() {
    let (a, notes) = greedy("explore");
    assert_within_ceiling(&a);
    assert_eq!(a.access.tools, ["read", "search"]);
    assert!(a.access.write.is_empty() && a.access.exec.is_empty(), "{:?}", a.access);
    assert_eq!(a.access.read, ["**"]);
    for key in ["tools", "write", "exec"] {
        assert!(notes.iter().any(|n| n.starts_with(&format!("agents.wide.{key}:"))), "{key}: {notes:?}");
    }
}

#[test]
fn clamp_reviewer_has_the_check_shell_and_no_write() {
    let (a, notes) = greedy("reviewer");
    assert_within_ceiling(&a);
    assert_eq!(a.access.tools, ["read", "search", "shell"]);
    assert!(a.access.write.is_empty());
    assert_eq!(a.access.exec, ["make test", "rm -rf *"], "exec is allowed for a reviewer");
    assert!(notes.iter().any(|n| n.starts_with("agents.wide.write:")), "{notes:?}");
}

#[test]
fn clamp_utility_has_nothing() {
    let (a, notes) = greedy("utility");
    assert_within_ceiling(&a);
    let Access { tools, read, write, exec, network, mcp } = &a.access;
    assert!(tools.is_empty() && read.is_empty() && write.is_empty() && exec.is_empty() && mcp.is_empty(), "{:?}", a.access);
    assert_eq!(network, &Network::Off);
    for key in ["tools", "read", "write", "exec", "mcp", "network"] {
        assert!(notes.iter().any(|n| n.starts_with(&format!("agents.wide.{key}:"))), "{key}: {notes:?}");
    }
}

#[test]
fn narrowing_is_always_allowed_and_the_clamp_runs_for_a_built_in_name_too() {
    let s = with_def("explore", json!({"tools": ["read"], "write": ["docs/**"]}));
    let (a, notes) = agents::resolve_checked("explore", &s).unwrap();
    assert_eq!(a.access.tools, ["read"]);
    assert!(a.access.write.is_empty(), "an explorer never writes, even by its own name");
    assert!(notes.iter().any(|n| n.starts_with("agents.explore.write:")), "{notes:?}");
    let warnings = agents::check(&s);
    assert!(warnings.iter().any(|w| w.starts_with("agents.explore.write:")), "{warnings:?}");
}

#[test]
fn a_network_host_list_is_cut_to_the_ceiling_and_off_stays_off() {
    let s = with_def("wide", json!({"base": "worker", "network": "ask"}));
    assert_eq!(agents::resolve("wide", &s).unwrap().access.network, Network::Ask);
    let s = with_def("wide", json!({"base": "worker", "network": "off"}));
    assert_eq!(agents::resolve("wide", &s).unwrap().access.network, Network::Off);
    let s = with_def("wide", json!({"base": "utility", "network": "ask"}));
    let (a, notes) = agents::resolve_checked("wide", &s).unwrap();
    assert_eq!(a.access.network, Network::Off);
    assert!(notes.iter().any(|n| n.starts_with("agents.wide.network:")), "{notes:?}");
    assert_eq!(agents::resolve("worker", &plain()).unwrap().access.network, Network::Off, "a subagent has no network by default");
    assert_eq!(agents::resolve("orchestrator", &plain()).unwrap().access.network, Network::Hosts(names(&["*"])));
}

// ---------------------------------------------------------------------------------------
// New agents: shape, defaults, rejected values

#[test]
fn a_new_agent_derives_its_defaults_from_its_base() {
    let s = with_def("docs-writer", json!({"base": "worker", "description": "Writes docs", "id_prefix": "d"}));
    let a = agents::resolve("docs-writer", &s).unwrap();
    let worker = agents::resolve("worker", &s).unwrap();
    assert_eq!((a.name.as_str(), a.base, a.description.as_str(), a.id_prefix), ("docs-writer", Base::Worker, "Writes docs", 'D'));
    assert_eq!((&a.models, &a.effort, &a.access, a.max_turns), (&worker.models, &worker.effort, &worker.access, worker.max_turns));
    let bare = agents::resolve("docs-writer", &with_def("docs-writer", json!({"base": "explore"}))).unwrap();
    assert_eq!((bare.id_prefix, bare.description.as_str()), ('E', ""), "the base's initial, and no description");
}

#[test]
fn an_entry_sets_its_own_models_effort_prompt_skills_and_caps() {
    let s = with_def(
        "docs-writer",
        json!({
            "base": "worker", "models": ["p/docs"], "effort": "high", "prompt": "agents/docs.md",
            "skills": ["style"], "max_turns": 25, "budget_usd": 1.5, "budget_tokens": 90000,
            "deviation": {"stop_after": 1, "on_unapproved": "kill"},
        }),
    );
    let a = agents::resolve("docs-writer", &s).unwrap();
    assert_eq!(a.models.iter().map(ToString::to_string).collect::<Vec<_>>(), ["p/docs"]);
    assert_eq!((a.effort.as_str(), a.prompt.as_deref(), a.max_turns), ("high", Some("agents/docs.md"), 25));
    assert_eq!((a.skills.clone(), a.budget_usd, a.budget_tokens), (names(&["style"]), Some(1.5), Some(90_000)));
    let dev = a.deviation.expect("the override is kept");
    assert_eq!((dev.stop_after, dev.require_reason), (Some(1), None));
}

#[test]
fn rejected_values_name_the_entry_and_the_rule() {
    let case = |table: Value| invalid(agents::resolve("x", &with_def("x", table)));
    assert!(case(json!({"tools": ["read"]})).contains("`base` is required"));
    assert!(case(json!({"base": "worker", "effort": "extreme"})).contains("effort"));
    assert!(case(json!({"base": "worker", "max_turns": 0})).contains("max_turns"));
    assert!(case(json!({"base": "worker", "max_turns": 501})).contains("max_turns"));
    assert!(case(json!({"base": "worker", "budget_usd": 0.0})).contains("budget_usd"));
    assert!(case(json!({"base": "worker", "budget_tokens": 0})).contains("budget_tokens"));
    assert!(case(json!({"base": "worker", "id_prefix": "7"})).contains("id_prefix"));
    assert!(case(json!({"base": "mage"})).contains("mage"));
    let bad_name = agents::resolve("Docs Writer", &with_def("Docs Writer", json!({"base": "worker"})));
    assert!(invalid(bad_name).contains("a-z"));
    assert!(agents::resolve("x", &with_def("x", json!({"base": "worker"}))).is_ok());
}

#[test]
fn judge_and_default_are_model_lists_not_agents() {
    let mut s = plain();
    s.workflow.agent_defs.insert("judge".into(), json!({"base": "worker"}));
    assert!(matches!(agents::resolve("judge", &s), Err(AgentError::Unknown(_))));
    assert!(!agents::defined(&s).contains(&"judge".to_string()));
}

// ---------------------------------------------------------------------------------------
// May spawn

#[test]
fn the_orchestrator_may_spawn_the_four_sub_roles_by_default() {
    let a = agents::resolve("orchestrator", &plain()).unwrap();
    assert_eq!(a.may_spawn, ["explore", "worker", "implementor", "reviewer"]);
    for name in ["implementor", "worker", "explore", "reviewer", "utility"] {
        assert!(agents::resolve(name, &plain()).unwrap().may_spawn.is_empty(), "{name} is at depth 1");
    }
}

#[test]
fn may_spawn_is_honoured_on_the_orchestrator_only() {
    let s = with_def("orchestrator", json!({"may_spawn": ["worker", "docs-writer"]}));
    assert_eq!(agents::resolve("orchestrator", &s).unwrap().may_spawn, ["worker", "docs-writer"]);
    let warnings = agents::check(&s);
    assert!(warnings.iter().any(|w| w.starts_with("agents.orchestrator.may_spawn:") && w.contains("docs-writer")), "{warnings:?}");

    let s = with_def("worker", json!({"may_spawn": ["explore"]}));
    let (a, notes) = agents::resolve_checked("worker", &s).unwrap();
    assert!(a.may_spawn.is_empty(), "a depth-1 agent spawns nothing");
    assert!(notes.iter().any(|n| n.starts_with("agents.worker.may_spawn:")), "{notes:?}");
}

// ---------------------------------------------------------------------------------------
// Layers and trust

#[test]
fn a_project_file_cannot_widen_an_agent_until_the_user_approves_it() {
    let env = Env::new();
    env.global_toml("version = 2\n[agents.docs-writer]\nbase = \"worker\"\ndescription = \"Writes docs\"\n");
    env.project_toml("[agents.docs-writer]\nexec = [\"cargo test\"]\nwrite = [\"docs/**\"]\nmax_turns = 12\n");
    let (before, _) = env.load();
    let a = agents::resolve("docs-writer", &before).unwrap();
    assert!(a.access.exec.is_empty(), "the project's exec is dropped until approval: {:?}", a.access);
    assert_eq!(a.access.write, ["**"], "so is its write list; the default stays");
    assert_eq!(a.max_turns, 12, "what is not on the trusted surface applies at once");
    assert!(before.warnings.iter().any(|w| w.contains("not approved")), "{:?}", before.warnings);

    env.approve();
    let (after, _) = env.load();
    let a = agents::resolve("docs-writer", &after).unwrap();
    assert_eq!(a.access.exec, ["cargo test"]);
    assert_eq!(a.access.write, ["docs/**"]);
}

#[test]
fn an_approved_project_still_cannot_pass_the_ceiling() {
    let env = Env::new();
    env.global_toml("version = 2\n[agents.looker]\nbase = \"explore\"\n");
    env.project_toml("[agents.looker]\nexec = [\"cargo test\"]\nwrite = [\"src/**\"]\ntools = [\"read\", \"edit\"]\n");
    env.approve();
    let (s, _) = env.load();
    let (a, notes) = agents::resolve_checked("looker", &s).unwrap();
    assert_within_ceiling(&a);
    assert_eq!((a.access.tools.clone(), a.access.exec.clone(), a.access.write.clone()), (names(&["read"]), Vec::new(), Vec::new()));
    assert!(notes.len() >= 3, "{notes:?}");
}

#[test]
fn agent_tables_load_without_unknown_key_warnings_and_reach_the_settings() {
    let env = Env::new();
    env.global_toml(
        "version = 2\n[agents.docs-writer]\nbase = \"worker\"\ndescription = \"Writes docs\"\nmodels = [\"p/docs\"]\neffort = \"high\"\n\
         prompt = \"agents/docs.md\"\nskills = [\"style\"]\ntools = [\"read\"]\nread = [\"**\"]\nwrite = [\"docs/**\"]\nexec = [\"make docs\"]\n\
         network = \"ask\"\nmcp = [\"docs\"]\nmax_turns = 30\nbudget_usd = 2.5\nbudget_tokens = 50000\nmay_spawn = []\nid_prefix = \"d\"\n\
         [agents.docs-writer.deviation]\nrequire_reason = \"block\"\nstop_after = 2\n",
    );
    let (s, sources) = env.load();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    let a = agents::resolve("docs-writer", &s).unwrap();
    assert_eq!((a.base, a.max_turns, a.access.network.clone()), (Base::Worker, 30, Network::Ask));
    assert_eq!((a.access.mcp.clone(), a.access.exec.clone()), (names(&["docs"]), names(&["make docs"])));
    assert_eq!(a.deviation.and_then(|d| d.stop_after), Some(2));
    let origin = sources.origin("workflow.agents.docs-writer.base").expect("the file that defines it").describe();
    assert!(origin.contains("workflow.toml"), "{origin}");
}

// ---------------------------------------------------------------------------------------
// Schema rows

#[test]
fn the_agent_rows_exist_and_the_four_widening_keys_are_trusted() {
    let registry = Registry::shared();
    let fields = [
        "base", "description", "models", "effort", "prompt", "skills", "tools", "read", "write", "exec", "network", "mcp", "max_turns",
        "budget_usd", "budget_tokens", "may_spawn", "id_prefix", "deviation.require_reason", "deviation.on_unapproved",
        "deviation.stop_after", "deviation.main_contract",
    ];
    for field in fields {
        let path = format!("workflow.agents.docs-writer.{field}");
        let row = registry.get(&path).unwrap_or_else(|| panic!("no row for {path}"));
        assert_eq!(row.file, ConfigFile::Workflow, "{path}");
        assert_eq!(row.trust, is_trusted_surface(&path), "{path}");
        assert_eq!(row.trust, ["prompt", "tools", "write", "exec", "network", "mcp"].contains(&field), "{path}");
    }
    let on_unapproved = registry.get("workflow.agents.x.deviation.on_unapproved").unwrap();
    assert!(on_unapproved.lockable, "deviation.on_unapproved is locked refuse<stop<kill, as its removed predecessor was");
    assert!(config::rules::check("workflow.agents.x.max_turns", &json!(0)).is_err());
    assert!(config::rules::check("workflow.agents.x.effort", &json!("extreme")).is_err());
    assert!(config::rules::check("workflow.agents.x.base", &json!("mage")).is_err());
    assert!(config::rules::check("workflow.agents.x.models", &json!(["p/m"])).is_ok());
}

// ---------------------------------------------------------------------------------------
// Display prefix registry

#[test]
fn a_registered_prefix_wins_in_initial_of_and_other_labels_are_unchanged() {
    assert_eq!(initial_of("agents-toml-docs"), 'A');
    register_prefix("agents-toml-docs", 'q');
    assert_eq!(initial_of("agents-toml-docs"), 'Q');
    assert_eq!((initial_of("worker"), initial_of("explore"), initial_of("reviewer")), ('W', 'E', 'R'));
}

// ---------------------------------------------------------------------------------------
// Per-agent models

#[tokio::test]
async fn the_agent_models_scope_is_visible_inside_and_gone_outside() {
    assert!(AgentModels::current().is_none());
    let scope = AgentModels { agent: "docs".into(), models: vec!["fa/two".parse().unwrap()], effort: Some(Effort::High) };
    let seen = scope.clone().scope(async { AgentModels::current() }).await;
    assert_eq!(seen, Some(scope));
    assert!(AgentModels::current().is_none());
    let empty = AgentModels { agent: "docs".into(), models: Vec::new(), effort: None };
    assert!(empty.scope(async { AgentModels::current() }).await.is_none(), "an empty list does not scope");
}

#[tokio::test]
async fn an_entry_with_its_own_models_picks_from_them_and_the_role_does_not() {
    let env = Env::new();
    env.write_home("config.toml", "[providers.fa]\nbase_url = \"http://127.0.0.1:1/v1\"\nformat = \"chat_completions\"\n");
    env.global_toml("version = 2\n[agents.worker]\nmodels = [\"fa/one\"]\n");
    let settings = Arc::new(env.load().0);
    let registry = teff_core::providers::registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let scripts: HashMap<String, Arc<dyn Provider>> = ["one", "two"]
        .into_iter()
        .map(|m| (m.to_string(), Arc::new(ScriptedProvider::new(vec![])) as Arc<dyn Provider>))
        .collect();
    let state = env.root().join("exhausted.json");
    let models = RoleModels::from_parts(
        settings,
        registry,
        state,
        Arc::new(move |_entry, model, _key| Ok(scripts[&model.id].clone())),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    );
    let own = AgentModels { agent: "docs".into(), models: vec!["fa/two".parse().unwrap()], effort: Some(Effort::High) };

    let role = models.pick(Role::Worker).unwrap();
    assert_eq!((role.key.model.as_str(), role.effort), ("one", Some(Effort::Low)));
    let picked = tokio::time::timeout(Duration::from_secs(10), own.clone().scope(async { models.pick(Role::Worker) }))
        .await
        .expect("a pick does not wait")
        .unwrap();
    assert_eq!((picked.key.model.as_str(), picked.effort), ("two", Some(Effort::High)));
    assert_eq!(models.current_for(Role::Worker, &own).map(|k| k.model), Some("two".into()));
    assert_eq!(models.current(Role::Worker).map(|k| k.model), Some("one".into()), "the role's own list is untouched");
    let still = models.pick(Role::Worker).unwrap();
    assert_eq!(still.key.model, "one", "the scope ended with its task");
}
