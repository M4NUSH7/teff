//! ADR 0006 A.1, A.2, A.6: role values from a shell, `key_env` and header masking, bounds.

use crate::config_common;

use std::fs;

use config_common::Env;
use teff_core::config::{self, ConfigError, Target, rules};

const RAW_KEY: &str = "sk-or-v1-0123456789abcdef0123456789abcdefa1b2";
const BEARER: &str = "Bearer tok-0123456789abcdef0123456789zz99";

fn set(env: &Env, key: &str, value: &str) -> config::Result<std::path::PathBuf> {
    config::set(&env.home, &env.project, key, value, Target::Global)
}

/// What `teff config` prints: warnings, then every leaf line.
fn config_output(env: &Env) -> String {
    let (settings, sources) = env.load();
    let mut out = settings.warnings.join("\n");
    out.push('\n');
    out.push_str(&config::show(&settings, &sources, None).unwrap().join("\n"));
    out
}

#[test]
fn missing_plan_policy_accepts_direct_and_fail_and_rejects_another_string() {
    let env = Env::new();
    let key = "workflow.gate.on_missing_plan";
    assert_eq!(rules::rule(key).unwrap().kind, rules::ValueKind::Choice(&["direct", "fail"]));
    for value in ["direct", "fail"] {
        assert!(rules::check(key, &serde_json::json!(value)).is_ok());
        set(&env, key, value).unwrap();
        assert_eq!(env.load().0.workflow.gate.on_missing_plan, value);
    }
    let before = fs::read_to_string(env.home.root().join("workflow.toml")).unwrap();
    assert!(rules::check(key, &serde_json::json!("retry")).is_err());
    assert!(set(&env, key, "retry").is_err());
    assert_eq!(fs::read_to_string(env.home.root().join("workflow.toml")).unwrap(), before);
}

#[test]
fn a_bare_provider_model_is_stored_as_a_one_element_list() {
    let env = Env::new();
    for role in ["orchestrator", "implementor", "worker", "reviewer", "utility", "default"] {
        set(&env, &format!("workflow.roles.{role}"), "openrouter/vendor/model:free").unwrap();
    }
    let text = fs::read_to_string(env.home.root().join("workflow.toml")).unwrap();
    let json = serde_json::to_value(toml::from_str::<toml::Table>(&text).unwrap()).unwrap();
    assert_eq!(json["agents"]["default"]["models"], serde_json::json!(["openrouter/vendor/model:free"]));
    let (settings, _) = env.load();
    assert_eq!(settings.workflow.roles.default[0].model, "vendor/model:free");
    assert_eq!(settings.workflow.roles.utility.len(), 1);
}

#[test]
fn a_json_list_still_works_and_a_bad_role_value_writes_nothing() {
    let env = Env::new();
    set(&env, "workflow.roles.worker", r#"["a/one", "b/two"]"#).unwrap();
    let before = fs::read_to_string(env.home.root().join("workflow.toml")).unwrap();
    assert_eq!(env.load().0.workflow.roles.worker.len(), 2);
    for bad in ["nomodel", r#"["a/one", "bad"]"#, "42"] {
        assert!(set(&env, "workflow.roles.worker", bad).is_err(), "{bad}");
    }
    assert_eq!(fs::read_to_string(env.home.root().join("workflow.toml")).unwrap(), before);
}

#[test]
fn a_default_model_means_no_role_is_unset() {
    let env = Env::new();
    set(&env, "workflow.roles.default", "fixture/m").unwrap();
    let (settings, _) = env.load();
    for role in [
        config::Role::Orchestrator,
        config::Role::Implementor,
        config::Role::Worker,
        config::Role::Reviewer,
        config::Role::Utility,
    ] {
        assert_eq!(settings.workflow.models_for(role).unwrap()[0].model, "m");
    }
}

#[test]
fn a_raw_key_in_key_env_is_refused_and_nothing_is_written() {
    let env = Env::new();
    env.write_home("config.toml", "# keep me\n[providers.openrouter]\nkey_env = \"OPENROUTER_API_KEY\"\n");
    let before = fs::read_to_string(env.home.config_toml()).unwrap();
    let err = set(&env, "providers.openrouter.key_env", RAW_KEY).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("providers.openrouter.key_env does not name an environment variable (sk-…a1b2); store keys with teff provider add openrouter"), "{text}");
    assert!(!text.contains(RAW_KEY));
    assert!(matches!(err, ConfigError::Invalid { .. }));
    assert_eq!(fs::read_to_string(env.home.config_toml()).unwrap(), before);
    set(&env, "providers.openrouter.key_env", "MY_KEY_2").unwrap();
    assert_eq!(
        env.load().0.config.providers["openrouter"].key_env.as_deref(),
        Some("MY_KEY_2")
    );
}

#[test]
fn a_raw_key_in_key_env_is_dropped_at_load_with_a_masked_warning() {
    let env = Env::new();
    env.write_home("config.toml", &format!("[providers.openrouter]\nkey_env = \"{RAW_KEY}\"\n"));
    let (settings, _) = env.load();
    assert_eq!(settings.config.providers["openrouter"].key_env, None);
    let warning = settings
        .warnings
        .iter()
        .find(|w| w.contains("key_env"))
        .expect("a key_env warning");
    assert_eq!(
        warning,
        "providers.openrouter.key_env does not name an environment variable (sk-…a1b2); store keys with teff provider add openrouter"
    );
}

#[test]
fn keys_never_appear_in_full_in_config_output_or_warnings() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        &format!(
            "[providers.openrouter]\nkey_env = \"{RAW_KEY}\"\n[providers.openrouter.headers]\nAuthorization = \"{BEARER}\"\nX-Title = \"teff\"\n"
        ),
    );
    let out = config_output(&env);
    assert!(!out.contains(RAW_KEY), "{out}");
    assert!(!out.contains(BEARER), "{out}");
    assert!(out.contains("providers.openrouter.headers.Authorization = \"…zz99\""), "{out}");
    assert!(out.contains("providers.openrouter.headers.X-Title = \"teff\""), "{out}");
    // A header written through set is masked in the confirmation-free output as well.
    set(&env, "providers.openrouter.headers.x-api-key", RAW_KEY).unwrap();
    let out = config_output(&env);
    assert!(!out.contains(RAW_KEY), "{out}");
    assert!(out.contains("x-api-key = \"sk-…a1b2\""), "{out}");
}

#[test]
fn leaves_mask_secret_shaped_values_when_built() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        &format!("[providers.p]\nbase_url = \"https://x\"\nformat = \"chat_completions\"\n[providers.p.headers]\napi-key = \"{RAW_KEY}\"\nMy-Token = \"{RAW_KEY}\"\n"),
    );
    let (settings, sources) = env.load();
    for leaf in config::leaves(&settings, &sources) {
        assert!(!leaf.value.to_string().contains(RAW_KEY), "{}", leaf.key);
    }
    assert!(rules::is_secret_header("AUTHORIZATION") && rules::is_secret_header("x-goog-api-key"));
    assert!(!rules::is_secret_header("X-Title"));
}

#[test]
fn out_of_range_values_are_refused_by_set() {
    let env = Env::new();
    env.write_home("config.toml", "# comment\n[routing.difficulty]\nfiles = 0.25\n");
    // an existing version 1 workflow.json is the file `set` writes, so `workflow.version = 2` is refused
    env.write_home("workflow.json", r#"{"version": 1}"#);
    let before = fs::read_to_string(env.home.config_toml()).unwrap();
    let err = set(&env, "routing.difficulty.files", "123124").unwrap_err();
    assert!(err.to_string().contains("routing.difficulty.files must be between 0 and 1"), "{err}");
    for (key, value) in [
        ("context.compact_at", "1.5"),
        ("local.judge_timeout_ms", "-1"),
        ("subagents.max", "0"),
        ("local.judge", "big"),
        ("general.update_check", "maybe"),
        ("workflow.gate.pass", "2"),
        ("workflow.effort.worker", "extreme"),
        ("workflow.effort.utility", "extreme"),
        ("workflow.git.push", "always"),
        ("workflow.version", "2"),
    ] {
        assert!(set(&env, key, value).is_err(), "{key} = {value}");
    }
    assert_eq!(fs::read_to_string(env.home.config_toml()).unwrap(), before);
    set(&env, "routing.difficulty.files", "0.5").unwrap();
    assert_eq!(env.load().0.config.routing.difficulty.files, 0.5);
}

#[test]
fn out_of_range_values_at_load_warn_and_use_the_default() {
    let env = Env::new();
    env.write_home("config.toml", "[routing.difficulty]\nfiles = 123124\nlines = 0.3\n[context]\ncompact_at = 7\n");
    env.write_home("workflow.json", r#"{"gate": {"pass": 1.5, "max_replans": 3}}"#);
    let (settings, _) = env.load();
    assert_eq!(settings.config.routing.difficulty.files, 0.25);
    assert_eq!(settings.config.routing.difficulty.lines, 0.3);
    assert_eq!(settings.config.context.compact_at, 0.6);
    assert_eq!(settings.workflow.gate.pass, 0.85);
    assert_eq!(settings.workflow.gate.max_replans, 3);
    let w = settings.warnings.join("\n");
    assert!(w.contains("routing.difficulty.files must be between 0 and 1"), "{w}");
    assert!(w.contains("context.compact_at must be between 0 and 1"), "{w}");
    assert!(w.contains("workflow.gate.pass must be between 0 and 1"), "{w}");
    assert_eq!(settings.warnings.len(), 3, "{w}");
}

#[test]
fn every_numeric_enum_and_boolean_leaf_has_a_rule() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[providers.p]\nbase_url = \"https://x\"\nformat = \"chat_completions\"\n[providers.p.models.m]\nprice_input = 1.0\nprice_output = 2.0\nprice_cache_read = 0.1\nprice_cache_write = 0.2\ncontext_window = 1000\n[mcp.servers.docs]\nenabled = true\n[[hooks]]\nevent = \"pre_tool\"\nrun = \"x\"\n",
    );
    env.write_home("workflow.json", r#"{"hooks": [{"event": "turn_end", "run": "y"}]}"#);
    let (settings, sources) = env.load();
    let mut missing = Vec::new();
    for leaf in config::leaves(&settings, &sources) {
        let typed = matches!(leaf.value, serde_json::Value::Number(_) | serde_json::Value::Bool(_));
        if typed && rules::rule(&leaf.key).is_none() {
            missing.push(leaf.key.clone());
        }
        // enums: every leaf whose default is one of a closed set
        if leaf.key.ends_with("output_style") || leaf.key.contains("effort.") {
            assert!(rules::rule(&leaf.key).is_some(), "{}", leaf.key);
        }
    }
    for key in ["hooks.event", "hooks.timeout_ms", "workflow.hooks.event", "workflow.hooks.timeout_ms", "local.judge_timeout_ms", "providers.p.format", "mcp.servers.docs.default", "permissions.mode", "local.judge", "workflow.git.commit", "workflow.git.dirty_tree"] {
        assert!(rules::rule(key).is_some(), "{key}");
    }
    assert!(missing.is_empty(), "no rule for {missing:?}");
    // Every rule accepts the default value of its key.
    for leaf in config::leaves(&settings, &sources) {
        rules::check(&leaf.key, &leaf.value).unwrap();
    }
}

#[test]
fn review_when_and_budget_on_limit_refuse_a_value_outside_their_choices() {
    let env = Env::new();
    for (key, bad, good) in [
        ("workflow.review.when", "sometimes", "per_plan"),
        ("workflow.budget.on_limit", "explode", "pause"),
    ] {
        let err = set(&env, key, bad).unwrap_err().to_string();
        assert!(err.contains(&format!("{key} must be one of")), "{err}");
        set(&env, key, good).unwrap();
    }
    assert_eq!(env.load().0.workflow.review.when, "per_plan");
    let w = env.load().0.warnings;
    assert!(w.is_empty(), "{w:?}");
}

#[test]
fn a_v01_file_that_sets_the_keys_with_new_rows_loads_without_warnings() {
    let env = Env::new();
    env.write_home(
        "workflow.json",
        r#"{"git": {"base": "trunk", "branch": {"docs": "docs/{slug}"}, "protect": ["trunk"], "kinds": {"unit": ["u/*"]}}, "checks": {"test": "cargo test"}, "mcp": {"worker": ["docs"]}}"#,
    );
    let (settings, _) = env.load();
    assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
    assert_eq!(settings.workflow.git.base, "trunk");
    for key in ["workflow.git.base", "workflow.git.branch.docs", "workflow.git.protect", "workflow.git.kinds.unit", "workflow.mcp.worker", "workflow.checks.test"] {
        assert_eq!(rules::rule(key).unwrap().kind, rules::ValueKind::Text, "{key}");
    }
}

#[test]
fn every_rule_comes_from_one_registry_row() {
    let registry = config::schema::Registry::builtin();
    assert_eq!(rules::RULES.len(), registry.all().len());
    for key in registry.all() {
        let rule = rules::rule(key.path).expect(key.path);
        assert_eq!(rule.kind, key.kind.0, "{}", key.path);
    }
}

#[test]
fn clear_on_start_defaults_on_and_takes_only_a_bool() {
    let env = Env::new();
    let (settings, _) = env.load();
    assert!(settings.config.general.clear_on_start);
    assert!(matches!(
        rules::rule("general.clear_on_start").map(|r| &r.kind),
        Some(rules::ValueKind::Bool)
    ));
    assert!(set(&env, "general.clear_on_start", "sometimes").is_err());
    set(&env, "general.clear_on_start", "false").unwrap();
    assert!(!env.load().0.config.general.clear_on_start);
}

#[test]
fn resize_settle_ms_defaults_to_400_and_takes_a_number_in_range() {
    let env = Env::new();
    assert_eq!(env.load().0.config.general.resize_settle_ms, 400);
    assert!(matches!(
        rules::rule("general.resize_settle_ms").map(|r| &r.kind),
        Some(rules::ValueKind::Int { min: 0, max: 2000 })
    ));
    assert!(set(&env, "general.resize_settle_ms", "soon").is_err());
    assert!(set(&env, "general.resize_settle_ms", "2001").is_err());
    assert!(set(&env, "general.resize_settle_ms", "-1").is_err());
    set(&env, "general.resize_settle_ms", "0").unwrap();
    assert_eq!(env.load().0.config.general.resize_settle_ms, 0);
    set(&env, "general.resize_settle_ms", "2000").unwrap();
    assert_eq!(env.load().0.config.general.resize_settle_ms, 2000);
}
