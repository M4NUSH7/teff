//! `teff config [key] [value]` (plan section 4): show with sources, validated writes that keep
//! comments and layout.

use crate::config_common;

use config_common::Env;
use teff_core::config::{
    ConfigError, Target, TrustState, is_trusted_surface, set, show, write_defaults,
};

fn lines(env: &Env, key: Option<&str>) -> Vec<String> {
    let (s, sources) = env.load();
    show(&s, &sources, key).unwrap()
}

fn set_global(env: &Env, key: &str, value: &str) -> ConfigResult {
    set(&env.home, &env.project, key, value, Target::Global)
}

fn set_project(env: &Env, key: &str, value: &str) -> ConfigResult {
    set(&env.home, &env.project, key, value, Target::Project)
}

type ConfigResult = teff_core::config::Result<std::path::PathBuf>;

#[test]
fn no_arguments_prints_every_leaf_with_a_source() {
    let env = Env::new();
    let all = lines(&env, None);
    // permissions keys live in /permissions now (32/01): bare `teff config` lists none
    assert!(!all.iter().any(|l| l.starts_with("permissions.")), "{all:#?}");
    // Every table of plan sections 14 and 6 has leaves.
    for table in [
        "general.",
        "subagents.",
        "local.",
        "context.",
        "routing.difficulty.",
        "workflow.roles.",
        "workflow.effort.",
        "workflow.routing.",
        "workflow.gate.",
        "workflow.review.",
        "workflow.checks.",
        "workflow.git.",
        "workflow.budget.",
        "workflow.output_style",
        "workflow.mcp",
        "workflow.hooks",
        "providers",
        "mcp.servers",
        "hooks",
    ] {
        assert!(
            all.iter().any(|l| l.starts_with(table)),
            "no leaf under `{table}`"
        );
    }
    for l in &all {
        let (_, source) = l
            .rsplit_once("  # ")
            .unwrap_or_else(|| panic!("no source in `{l}`"));
        assert_eq!(source, "default");
    }
    for want in [
        "general.output_style = \"efficient\"  # default",
        "subagents.max = 3  # default",
        "context.memory_budget = 1500  # default",
        "workflow.roles.orchestrator = []  # default",
        "workflow.git.base = \"main\"  # default",
        "workflow.checks.test = unset  # default",
    ] {
        assert!(all.iter().any(|l| l == want), "missing `{want}`");
    }
}

#[test]
fn a_key_prints_its_value_and_source() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let cfg = env.home.config_toml().display().to_string();
    assert_eq!(
        lines(&env, Some("general.output_style")),
        [format!("general.output_style = \"efficient\"  # {cfg}")]
    );
}

#[test]
fn a_table_key_prints_every_leaf_below_it_and_no_sibling() {
    let env = Env::new();
    let got = lines(&env, Some("workflow.gate"));
    assert_eq!(got.len(), 5, "{got:?}");
    assert!(got.iter().any(|l| l.starts_with("workflow.gate.on_missing_plan = ")), "{got:?}");
    assert!(got.iter().all(|l| l.starts_with("workflow.gate.")));
    // A prefix of a name is not a table: `general.output` selects nothing.
    assert!(show_err(&env, "general.output").is_some());
}

fn show_err(env: &Env, key: &str) -> Option<ConfigError> {
    let (s, sources) = env.load();
    show(&s, &sources, Some(key)).err()
}

#[test]
fn an_unknown_key_is_an_error_listing_the_nearest_known_keys() {
    let env = Env::new();
    let Some(ConfigError::UnknownKey { key, nearest }) = show_err(&env, "general.output_stile")
    else {
        panic!("expected UnknownKey");
    };
    assert_eq!(key, "general.output_stile");
    assert_eq!(
        nearest.first().map(String::as_str),
        Some("general.output_style")
    );
    assert!(nearest.len() <= 3);
    let msg = show_err(&env, "general.output_stile").unwrap().to_string();
    assert!(msg.contains("general.output_style"), "{msg}");

    // Setting an unknown key is the same error and writes nothing.
    let err = set_global(&env, "general.output_stile", "descriptive").unwrap_err();
    assert!(matches!(err, ConfigError::UnknownKey { .. }), "{err:?}");
    assert!(!env.home.config_toml().exists());
    let err = set_global(&env, "workflow.git.bse", "dev").unwrap_err();
    assert!(matches!(err, ConfigError::UnknownKey { .. }), "{err:?}");
    assert!(!env.home.workflow_json().exists());
}

#[test]
fn format_under_a_model_override_lists_nearest_keys() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[providers.custom.models.m]\nprice_input = 1.0\nprice_output = 2.0\ncontext_window = 1000\n",
    );
    let Some(ConfigError::UnknownKey { key, nearest }) =
        show_err(&env, "providers.custom.models.m.format")
    else {
        panic!("expected UnknownKey");
    };
    assert_eq!(key, "providers.custom.models.m.format");
    assert!(!nearest.is_empty(), "{nearest:?}");
    let msg = show_err(&env, "providers.custom.models.m.format")
        .unwrap()
        .to_string();
    assert!(msg.contains("nearest known keys"), "{msg}");
    let err = set_global(&env, "providers.custom.models.m.format", "messages").unwrap_err();
    assert!(matches!(err, ConfigError::UnknownKey { .. }), "{err:?}");
}

#[test]
fn set_then_show_reports_the_value_and_the_global_file_and_keeps_comments() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let path = set_global(&env, "general.output_style", "descriptive").unwrap();
    assert_eq!(path, env.home.config_toml());

    let cfg = env.home.config_toml().display().to_string();
    assert_eq!(
        lines(&env, Some("general.output_style")),
        [format!("general.output_style = \"descriptive\"  # {cfg}")]
    );

    let text = std::fs::read_to_string(&path).unwrap();
    // The whole file differs from the default in exactly the edited value.
    let default = teff_core::config::DEFAULT_CONFIG_TOML;
    assert_eq!(
        text,
        default.replace(
            "output_style = \"efficient\"      #",
            "output_style = \"descriptive\"      #"
        )
    );
    assert!(
        text.contains("# teff machine settings."),
        "leading comment kept"
    );
    assert!(
        text.contains("# or \"descriptive\""),
        "trailing comment on the edited line kept"
    );
    assert!(
        text.contains("memory_budget = 1500            # tokens of memory per turn"),
        "layout elsewhere kept"
    );
}

#[test]
fn comments_survive_a_write_to_a_hand_written_file() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "# my notes\n[general]\n# keep me\nupdate_check = true # inline\n\n[context]\nmemory_budget = 1500\n",
    );
    set_global(&env, "context.memory_budget", "2500").unwrap();
    set_global(&env, "general.update_check", "false").unwrap();
    assert_eq!(
        std::fs::read_to_string(env.home.config_toml()).unwrap(),
        "# my notes\n[general]\n# keep me\nupdate_check = false # inline\n\n[context]\nmemory_budget = 2500\n"
    );
}

#[test]
fn values_are_read_as_the_type_the_key_accepts() {
    let env = Env::new();
    set_global(&env, "general.update_check", "false").unwrap();
    set_global(&env, "context.compact_at", "0.5").unwrap();
    set_global(&env, "context.memory_budget", "2000").unwrap();
    set_global(&env, "local.judge", "remote").unwrap();
    // A numeric-looking string for a string key stays a string.
    set_global(&env, "providers.custom.window", "5").unwrap();
    set_global(&env, "providers.custom.base_url", "https://example.com/v1").unwrap();
    set_global(&env, "permissions.deny", "[\"shell(rm *)\"]").unwrap();

    let (s, _) = env.load();
    assert!(!s.config.general.update_check);
    assert_eq!(s.config.context.compact_at, 0.5);
    assert_eq!(s.config.context.memory_budget, 2000);
    assert_eq!(format!("{:?}", s.config.local.judge), "Remote");
    assert_eq!(s.config.providers["custom"].window.as_deref(), Some("5"));
    assert_eq!(
        s.config.providers["custom"].base_url.as_deref(),
        Some("https://example.com/v1")
    );
    assert_eq!(s.config.permissions.deny, ["shell(rm *)"]);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
}

#[test]
fn an_invalid_value_is_refused_and_the_file_is_left_alone() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let before = std::fs::read_to_string(env.home.config_toml()).unwrap();
    for (key, value) in [
        ("general.output_style", "loud"),
        ("local.judge", "turbo"),
        ("plan.judge_wait_ms", "99999"),
        ("context.memory_budget", "lots"),
        ("subagents.max", "-1"),
        ("providers.custom.api_key", "sk-not-a-real-key"),
        ("providers.custom.format", "carrier_pigeon"),
    ] {
        let err = set_global(&env, key, value).unwrap_err();
        assert!(!matches!(err, ConfigError::Io { .. }), "{key}: {err:?}");
        assert_eq!(
            std::fs::read_to_string(env.home.config_toml()).unwrap(),
            before,
            "{key} {value} changed the file"
        );
    }
}

#[test]
fn yolo_cannot_be_set_through_the_command() {
    let env = Env::new();
    let err = set_global(&env, "permissions.mode", "yolo").unwrap_err();
    assert!(err.to_string().contains("yolo"), "{err}");
    assert!(!env.home.config_toml().exists());
    set_global(&env, "permissions.mode", "auto").unwrap();
    assert_eq!(
        lines(&env, Some("permissions.mode"))[0]
            .split("  #")
            .next()
            .unwrap(),
        "permissions.mode = \"auto\""
    );
}

#[test]
fn project_flag_writes_the_project_file_and_overrides_the_global_one() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let global_before = std::fs::read_to_string(env.home.config_toml()).unwrap();

    let path = set_project(&env, "context.memory_budget", "3").unwrap();
    assert_eq!(path, env.root().join(".teff").join("config.toml"));
    assert_eq!(
        std::fs::read_to_string(env.home.config_toml()).unwrap(),
        global_before
    );

    set_global(&env, "context.memory_budget", "8").unwrap();
    let project = path.display().to_string();
    assert_eq!(
        lines(&env, Some("context.memory_budget")),
        [format!("context.memory_budget = 3  # {project}")]
    );
}

#[test]
fn the_trusted_surface_is_named_once() {
    for key in ["hooks", "hooks.0.run", "mcp.x", "permissions.allow", "workflow.checks", "workflow.hooks.a", "workflow.mcp"] {
        assert!(is_trusted_surface(key), "{key}");
    }
    for key in ["local.judge_timeout_ms", "workflow.roles.worker", "workflow", "general.output_style", ""] {
        assert!(!is_trusted_surface(key), "{key}");
    }
}

#[test]
fn a_key_in_the_trusted_surface_needs_approval_on_the_next_load() {
    let env = Env::new();
    assert_eq!(env.load().0.trust, TrustState::NotNeeded);
    set_project(&env, "permissions.allow", "[\"shell(npm *)\"]").unwrap();
    let (s, _) = env.load();
    assert!(matches!(s.trust, TrustState::NeedsApproval { .. }));
    assert_eq!(
        s.config.permissions.allow,
        teff_core::config::Config::default().permissions.allow
    );
    env.approve();
    assert_eq!(env.load().0.config.permissions.allow, ["shell(npm *)"]);
}

#[test]
fn workflow_keys_are_addressed_with_a_prefix_and_written_as_pretty_json_in_key_order() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let path = set_global(&env, "workflow.git.base", "trunk").unwrap();
    assert_eq!(path, env.home.workflow_json());

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.ends_with("}\n"));
    assert!(
        text.contains("\n  \"roles\": {\n"),
        "pretty-printed: {text}"
    );
    let at = |k: &str| {
        text.find(&format!("\"{k}\""))
            .unwrap_or_else(|| panic!("no {k}"))
    };
    assert!(
        at("version") < at("roles")
            && at("roles") < at("effort")
            && at("effort") < at("git")
            && at("git") < at("budget")
            && at("budget") < at("hooks"),
        "key order preserved: {text}"
    );
    let git = &text[at("git")..at("output_style")];
    assert!(git.contains("\"base\": \"trunk\""));
    assert!(
        git.find("\"enabled\"").unwrap() < git.find("\"base\"").unwrap()
            && git.find("\"base\"").unwrap() < git.find("\"branch\"").unwrap(),
        "keys inside a table keep their order: {git}"
    );

    let wf = env.home.workflow_json().display().to_string();
    assert_eq!(
        lines(&env, Some("workflow.git.base")),
        [format!("workflow.git.base = \"trunk\"  # {wf}")]
    );
}

#[test]
fn workflow_values_are_json_and_validated() {
    let env = Env::new();
    // A version 1 file already there is edited in place.
    write_defaults(&env.home).unwrap();
    set_global(&env, "workflow.roles.worker", "[\"fixture/vendor/model\"]").unwrap();
    set_global(&env, "workflow.budget.session_usd", "2.5").unwrap();
    set_global(&env, "workflow.review.independent_model", "false").unwrap();
    set_global(&env, "workflow.subagents.max", "5").unwrap();
    let (s, sources) = env.load();
    assert_eq!(s.workflow.roles.worker[0].model, "vendor/model");
    assert_eq!(s.workflow.budget.session_usd, 2.5);
    assert!(!s.workflow.review.independent_model);
    assert_eq!(
        s.config.subagents.max, 5,
        "the workflow cap wins over config.toml"
    );
    assert_eq!(
        sources.of("subagents.max"),
        env.home.workflow_json().display().to_string()
    );

    let before = std::fs::read_to_string(env.home.workflow_json()).unwrap();
    for (key, value) in [
        ("workflow.version", "2"),
        ("workflow.roles.worker", "[\"not-a-model\"]"),
        ("workflow.budget.session_usd", "plenty"),
        ("workflow.gate.max_replans", "-3"),
    ] {
        assert!(set_global(&env, key, value).is_err(), "{key} {value}");
        assert_eq!(
            std::fs::read_to_string(env.home.workflow_json()).unwrap(),
            before
        );
    }
}

#[test]
fn workflow_keys_go_to_the_project_workflow_with_the_project_flag() {
    let env = Env::new();
    let path = set_project(&env, "workflow.git.base", "develop").unwrap();
    assert_eq!(path, env.root().join(".teff").join("workflow.toml"));
    assert_eq!(env.load().0.workflow.git.base, "develop");
    assert!(!env.home.workflow_json().exists());
}

#[test]
fn editing_a_broken_file_names_it_instead_of_overwriting_it() {
    let env = Env::new();
    let path = env.write_home("config.toml", "[general\n");
    let err = set_global(&env, "general.update_check", "false").unwrap_err();
    assert!(matches!(err, ConfigError::Parse { .. }), "{err:?}");
    assert!(err.to_string().contains(&path.display().to_string()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[general\n");

    let path = env.write_home("workflow.json", "{ nope");
    let err = set_global(&env, "workflow.git.base", "x").unwrap_err();
    assert!(
        err.to_string().contains(&path.display().to_string()),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ nope");
}

#[test]
fn set_creates_the_file_and_the_project_folder_when_missing() {
    let env = Env::new();
    assert!(!env.root().join(".teff").exists());
    set_project(&env, "general.update_check", "false").unwrap();
    assert_eq!(
        std::fs::read_to_string(env.root().join(".teff").join("config.toml")).unwrap(),
        "[general]\nupdate_check = false\n"
    );
    assert!(!env.load().0.config.general.update_check);
}

#[test]
fn a_workflow_key_is_written_to_the_workflow_toml_when_one_exists() {
    let env = Env::new();
    let path = env.global_toml("# kept\nversion = 2\n");
    let written = set_global(&env, "workflow.roles.worker", "fixture/w").unwrap();
    assert_eq!(written, path);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# kept\n"), "{text}");
    assert!(text.contains("[agents.worker]") && text.contains("models = [\"fixture/w\"]"), "{text}");
    assert!(!env.home.root().join("workflow.json").exists());
    let (s, sources) = env.load();
    assert_eq!(s.workflow.roles.worker[0].to_string(), "fixture/w");
    assert_eq!(sources.of("workflow.roles.worker"), path.display().to_string());

    set_global(&env, "workflow.git.base", "trunk").unwrap();
    assert_eq!(env.load().0.workflow.git.base, "trunk");
    set_global(&env, "workflow.preset", "none").unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("preset = \"none\""));
}

#[test]
fn a_toml_write_that_the_loader_would_refuse_writes_nothing() {
    let env = Env::new();
    let path = env.global_toml("version = 2\n");
    let err = set_global(&env, "workflow.gate.pass", "2").unwrap_err();
    assert!(err.to_string().contains("gate.pass"), "{err}");
    let err = set_global(&env, "workflow.gat.pass", "1").unwrap_err();
    assert!(matches!(err, ConfigError::UnknownKey { .. }), "{err:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "version = 2\n");
}

#[test]
fn a_workflow_json_is_still_written_when_it_is_the_only_workflow_file() {
    let env = Env::new();
    let json = env.write_project(".teff/workflow.json", r#"{"version":1}"#);
    let path = set_project(&env, "workflow.git.base", "trunk").unwrap();
    assert_eq!(path, json);
    assert!(!env.root().join(".teff").join("workflow.toml").exists());
}

#[test]
fn a_fresh_home_takes_the_v2_only_workflow_keys_in_a_new_workflow_toml() {
    let env = Env::new();
    let path = set_global(&env, "workflow.policy.lock", r#"["review.when"]"#).unwrap();
    assert_eq!(path, env.home.root().join("workflow.toml"));
    assert!(!env.home.workflow_json().exists());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("lock = [\"review.when\"]"), "{text}");
    set_project(&env, "workflow.preset", "standard").unwrap();
    assert!(env.root().join(".teff").join("workflow.toml").exists());
}
