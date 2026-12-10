//! Merge, sources, validation and the refusals (spec: merge rule, `Config`, loading).

use crate::config_common;

use config_common::Env;
use teff_gate::judge::JudgeMode;
use teff_core::config::{ConfigError, Leaf, OutputStyle, PermissionMode, WireFormat, leaves};

fn leaf(all: &[Leaf], key: &str) -> Leaf {
    all.iter()
        .find(|l| l.key == key)
        .unwrap_or_else(|| panic!("no leaf {key}"))
        .clone()
}

/// The two fixture folders, with the project's trusted surface approved so that its hooks and
/// permissions take part in the merge.
fn merged_env() -> Env {
    let env = Env::with_fixtures(Some("home"), Some("project"));
    env.approve();
    env
}

fn home_file(env: &Env, name: &str) -> String {
    env.home.root().join(name).display().to_string()
}

fn project_file(env: &Env, name: &str) -> String {
    env.root().join(".teff").join(name).display().to_string()
}

#[test]
fn project_overrides_global_key_by_key() {
    let env = merged_env();
    let (s, _) = env.load();
    let c = &s.config;
    // Set in both files: the project wins.
    assert_eq!(c.general.output_style, OutputStyle::Efficient);
    assert_eq!(c.local.judge_timeout_ms, 6000);
    // Set only globally: kept, even though the project sets a sibling key.
    assert!(!c.general.update_check);
    assert_eq!(c.local.judge, JudgeMode::Remote);
    assert_eq!(
        c.providers["custom"].base_url.as_deref(),
        Some("https://example.com/v1")
    );
    assert_eq!(
        c.providers["custom"].format,
        Some(WireFormat::ChatCompletions)
    );
    assert_eq!(c.providers["custom"].window.as_deref(), Some("5h"));
    // Set only in the project.
    assert_eq!(c.local.judge_cooldown_s, 90);
    assert_eq!(c.routing.difficulty.files, 0.5);
    // Untouched by either: the default.
    assert_eq!(c.routing.difficulty.lines, 0.20);
    assert_eq!(c.context.memory_budget, 1500);

    let w = &s.workflow;
    assert_eq!(w.git.base, "develop");
    assert!(
        w.git.enabled,
        "a sibling of the overridden key keeps its default"
    );
    assert_eq!(w.budget.session_usd, 1.5);
    assert_eq!(w.budget.on_limit, "pause");
}

#[test]
fn arrays_replace_except_the_three_that_concatenate() {
    let env = merged_env();
    let (s, _) = env.load();

    // Replace.
    assert_eq!(s.config.routing.difficulty.risk_patterns, ["**/project/**"]);
    let worker: Vec<String> = s
        .workflow
        .roles
        .worker
        .iter()
        .map(|m| m.to_string())
        .collect();
    assert_eq!(worker, ["fixture/local-w"]);
    assert_eq!(s.config.permissions.allow, ["shell(npm *)"]);
    // Only the global file sets the implementor list.
    assert_eq!(s.workflow.roles.implementor.len(), 2);

    // Concatenate, global then project.
    assert_eq!(
        s.config.permissions.deny,
        ["shell(rm -rf *)", "shell(curl *)"]
    );
    let runs: Vec<&str> = s.config.hooks.iter().map(|h| h.run.as_str()).collect();
    assert_eq!(runs, ["~/.teff/hooks/guard.sh", ".teff/hooks/guard.sh"]);
    let runs: Vec<&str> = s.workflow.hooks.iter().map(|h| h.run.as_str()).collect();
    assert_eq!(runs, ["~/.teff/hooks/after.sh", ".teff/hooks/after.sh"]);
}

#[test]
fn hook_fields_keep_their_values_and_the_documented_default_timeout() {
    let env = merged_env();
    let (s, _) = env.load();
    assert_eq!(s.config.hooks[0].timeout_ms, 3000);
    assert_eq!(s.config.hooks[0].matcher.as_deref(), Some("shell"));
    assert_eq!(
        s.config.hooks[1].timeout_ms, 5000,
        "plan section 13: default 5 s"
    );
    assert_eq!(s.workflow.hooks[0].matcher, None);
}

#[test]
fn every_merged_leaf_reports_its_source_file() {
    let env = merged_env();
    let (s, sources) = env.load();
    let all = leaves(&s, &sources);
    let (g_cfg, g_wf) = (
        home_file(&env, "config.toml"),
        home_file(&env, "workflow.json"),
    );
    let (p_cfg, p_wf) = (
        project_file(&env, "config.toml"),
        project_file(&env, "workflow.json"),
    );

    assert_eq!(leaf(&all, "general.output_style").source, p_cfg);
    assert_eq!(leaf(&all, "general.update_check").source, g_cfg);
    assert_eq!(leaf(&all, "local.judge").source, g_cfg);
    assert_eq!(leaf(&all, "local.judge_cooldown_s").source, p_cfg);
    assert_eq!(leaf(&all, "providers.custom.base_url").source, g_cfg);
    assert_eq!(leaf(&all, "context.compact_at").source, "default");
    assert_eq!(leaf(&all, "workflow.git.base").source, p_wf);
    assert_eq!(leaf(&all, "workflow.git.push").source, "default");
    assert_eq!(leaf(&all, "workflow.roles.implementor").source, g_wf);
    assert_eq!(leaf(&all, "workflow.roles.worker").source, p_wf);
    // A concatenated array came from both files.
    assert_eq!(
        leaf(&all, "permissions.deny").source,
        format!("{g_cfg} + {p_cfg}")
    );
    assert_eq!(
        leaf(&all, "workflow.hooks").source,
        format!("{g_wf} + {p_wf}")
    );

    // Nothing is left without a source.
    for l in &all {
        assert!(!l.source.is_empty(), "{} has no source", l.key);
    }
    // A table that holds only defaults still lists a leaf per key.
    assert!(all.iter().any(|l| l.key == "context.shell_output_max"));
}

#[test]
fn a_table_set_without_keys_is_the_source_of_the_keys_below_it() {
    let env = Env::new();
    let path = env.write_home("config.toml", "[mcp.servers.docs]\n");
    let (s, sources) = env.load();
    let all = leaves(&s, &sources);
    assert_eq!(
        leaf(&all, "mcp.servers.docs.enabled").source,
        path.display().to_string()
    );
    assert_eq!(
        leaf(&all, "mcp.servers.docs.default").source,
        path.display().to_string()
    );
}

#[test]
fn subagents_max_resolves_config_then_global_workflow_then_local_workflow() {
    let env = Env::new();
    let (g_cfg, g_wf) = (
        home_file(&env, "config.toml"),
        home_file(&env, "workflow.json"),
    );
    let (l_cfg, l_wf) = (
        project_file(&env, "config.toml"),
        project_file(&env, "workflow.json"),
    );
    let max = |env: &Env| {
        let (s, sources) = env.load();
        assert_eq!(
            s.config.subagents.max, s.workflow.subagents.max,
            "one effective cap"
        );
        (
            s.config.subagents.max,
            sources.of("subagents.max").to_string(),
        )
    };

    // Nothing sets it.
    assert_eq!(max(&env), (3, "default".into()));
    // Global config.toml.
    env.write_home("config.toml", "[subagents]\nmax = 4\n");
    assert_eq!(max(&env), (4, g_cfg));
    // Project config.toml beats the global one.
    env.write_project(".teff/config.toml", "[subagents]\nmax = 5\n");
    assert_eq!(max(&env), (5, l_cfg));
    // Global workflow.json beats both config.toml files.
    env.write_home("workflow.json", r#"{"version":1,"subagents":{"max":6}}"#);
    assert_eq!(max(&env), (6, g_wf));
    // Local workflow.json beats everything.
    env.write_project(
        ".teff/workflow.json",
        r#"{"version":1,"subagents":{"max":7}}"#,
    );
    assert_eq!(max(&env), (7, l_wf.clone()));
    // The workflow key reports the same source.
    let (_, sources) = env.load();
    assert_eq!(sources.of("workflow.subagents.max"), l_wf);
}

#[test]
fn subagents_max_ignores_a_workflow_that_does_not_set_it() {
    let env = Env::new();
    env.write_home("config.toml", "[subagents]\nmax = 9\n");
    env.write_home("workflow.json", r#"{"version":1,"git":{"base":"trunk"}}"#);
    let (s, _) = env.load();
    assert_eq!(s.config.subagents.max, 9);
    assert_eq!(s.workflow.subagents.max, 9);
}

#[test]
fn unknown_keys_warn_once_each_with_dotted_path_and_file() {
    let env = Env::new();
    let cfg = env.write_home(
        "config.toml",
        "[general]\ncolour = \"red\"\n\n[providers.custom]\nbase_url = \"https://x\"\nmystery = 1\n\n\
         [[hooks]]\nevent = \"pre_tool\"\nrun = \"x.sh\"\nflavour = \"y\"\n",
    );
    let wf = env.write_home(
        "workflow.json",
        r#"{"version":1,"git":{"colour":1},"extra":true}"#,
    );
    let (s, sources) = env.load();
    let mut got = s.warnings.clone();
    got.sort();
    let mut want = vec![
        format!("unknown key general.colour in {}", cfg.display()),
        format!("unknown key providers.custom.mystery in {}", cfg.display()),
        format!("unknown key hooks[0].flavour in {}", cfg.display()),
        format!("unknown key git.colour in {}", wf.display()),
        format!("unknown key extra in {}", wf.display()),
    ];
    want.sort();
    assert_eq!(got, want);

    // The unknown keys stay out of the typed value and out of the leaves.
    assert_eq!(
        s.config.providers["custom"].base_url.as_deref(),
        Some("https://x")
    );
    assert!(
        leaves(&s, &sources)
            .iter()
            .all(|l| !l.key.contains("colour"))
    );
}

#[test]
fn a_project_file_names_itself_in_its_warnings() {
    let env = Env::new();
    let cfg = env.write_project(".teff/config.toml", "[general]\ncolour = 1\n");
    let (s, _) = env.load();
    assert_eq!(
        s.warnings,
        [format!("unknown key general.colour in {}", cfg.display())]
    );
}

fn no_mixed_separators(s: &str) {
    assert!(
        !(s.contains('/') && s.contains('\\')),
        "mixed separators in {s}"
    );
}

#[test]
fn warnings_and_sources_use_one_separator_style() {
    let env = Env::new();
    env.write_home("config.toml", "[general]\ncolour = 1\n");
    let (s, sources) = env.load();
    for w in &s.warnings {
        no_mixed_separators(w);
    }
    for l in leaves(&s, &sources) {
        no_mixed_separators(&l.source);
    }
}

#[test]
fn a_broken_toml_file_is_an_error_naming_file_line_and_column() {
    let env = Env::new();
    let path = env.write_home(
        "config.toml",
        "[general]\noutput_style = \"efficient\"\nupdate_check = = true\n",
    );
    let err = env.try_load().unwrap_err();
    let ConfigError::Parse {
        path: p,
        line,
        column,
        ..
    } = &err
    else {
        panic!("expected a parse error, got {err:?}");
    };
    assert_eq!(p, &path);
    assert_eq!(*line, 3);
    assert_eq!(*column, 16, "points at the second `=`");
    assert!(
        err.to_string()
            .starts_with(&format!("{}:3:16:", path.display())),
        "{err}"
    );
}

#[test]
fn a_wrong_type_or_value_is_an_error_with_line_and_column() {
    let env = Env::new();
    let path = env.write_project(".teff/config.toml", "[general]\noutput_style = \"loud\"\n");
    let err = env.try_load().unwrap_err();
    let ConfigError::Parse {
        path: p,
        line,
        column,
        ..
    } = &err
    else {
        panic!("expected a parse error, got {err:?}");
    };
    assert_eq!((p, *line, *column), (&path, 2, 16));

    env.write_project(".teff/config.toml", "[context]\nmemory_budget = \"lots\"\n");
    assert!(matches!(
        env.try_load(),
        Err(ConfigError::Parse { line: 2, .. })
    ));
}

#[test]
fn a_broken_json_file_is_an_error_naming_file_line_and_column() {
    let env = Env::new();
    let path = env.write_project(
        ".teff/workflow.json",
        "{\n  \"version\": 1,\n  \"roles\": oops\n}\n",
    );
    let err = env.try_load().unwrap_err();
    let ConfigError::Parse {
        path: p,
        line,
        column,
        ..
    } = &err
    else {
        panic!("expected a parse error, got {err:?}");
    };
    assert_eq!(p, &path);
    assert_eq!(*line, 3);
    assert!(*column > 1);
    assert!(
        err.to_string().contains(&path.display().to_string()),
        "{err}"
    );
}

#[test]
fn a_broken_file_is_never_silently_ignored() {
    // Global and project, config and workflow: each broken file stops the load.
    for (global, rel, text) in [
        (true, "config.toml", "[general"),
        (false, ".teff/config.toml", "[general"),
        (true, "workflow.json", "{"),
        (false, ".teff/workflow.json", "[1, 2]"),
    ] {
        let env = Env::new();
        let path = if global {
            env.write_home(rel, text)
        } else {
            env.write_project(rel, text)
        };
        let err = env.try_load().unwrap_err();
        assert!(
            err.to_string().contains(&path.display().to_string()),
            "{err}"
        );
    }
}

#[test]
fn workflow_version_must_be_1() {
    let env = Env::new();
    env.write_home("workflow.json", r#"{"version":2}"#);
    let err = env.try_load().unwrap_err();
    assert!(err.to_string().contains("version must be 1"), "{err}");
}

#[test]
fn yolo_in_a_file_is_refused_with_a_warning_and_treated_as_manual() {
    // In the global file.
    let env = Env::new();
    let g = env.write_home("config.toml", "[permissions]\nmode = \"yolo\"\n");
    let (s, _) = env.load();
    assert_eq!(s.config.permissions.mode, PermissionMode::Manual);
    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    assert!(s.warnings[0].contains("yolo") && s.warnings[0].contains(&g.display().to_string()));

    // In the project file, whether or not the project is approved yet.
    let env = Env::new();
    env.write_home("config.toml", "[permissions]\nmode = \"auto\"\n");
    let p = env.write_project(".teff/config.toml", "[permissions]\nmode = \"yolo\"\n");
    let (s, _) = env.load();
    assert_eq!(
        s.config.permissions.mode,
        PermissionMode::Auto,
        "unapproved project permissions do not apply"
    );
    assert!(
        s.warnings
            .iter()
            .any(|w| w.contains("yolo") && w.contains(&p.display().to_string()))
    );
    env.approve();
    let (s, _) = env.load();
    assert_eq!(
        s.config.permissions.mode,
        PermissionMode::Manual,
        "yolo becomes manual, not the global auto"
    );
    assert!(s.warnings.iter().any(|w| w.contains("yolo")));
}

#[test]
fn auto_and_manual_are_the_only_modes_a_file_may_set() {
    let env = Env::new();
    env.write_home("config.toml", "[permissions]\nmode = \"auto\"\n");
    assert_eq!(env.load().0.config.permissions.mode, PermissionMode::Auto);
    env.write_home("config.toml", "[permissions]\nmode = \"reckless\"\n");
    assert!(matches!(env.try_load(), Err(ConfigError::Parse { .. })));
}

#[test]
fn a_literal_key_under_providers_is_an_error() {
    for (field, nested) in [
        ("api_key", ""),
        ("key", ""),
        ("token", ""),
        ("api_key", "headers."),
    ] {
        let env = Env::new();
        let text = if nested.is_empty() {
            format!("[providers.custom]\n{field} = \"sk-not-a-real-key\"\n")
        } else {
            format!("[providers.custom.headers]\n{field} = \"sk-not-a-real-key\"\n")
        };
        let path = env.write_home("config.toml", &text);
        let err = env.try_load().unwrap_err();
        let ConfigError::Invalid { path: p, message } = &err else {
            panic!("expected Invalid, got {err:?}");
        };
        assert_eq!(p, &path);
        assert!(
            message.contains(&format!("providers.custom.{nested}{field}")),
            "{message}"
        );
        assert!(
            message.contains("key_env"),
            "the message points at the way to do it: {message}"
        );
        assert!(
            !message.contains("sk-not-a-real-key"),
            "the value is never echoed"
        );
    }
}

#[test]
fn key_env_is_not_a_secret() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[providers.custom]\nbase_url = \"https://x\"\nkey_env = \"EXAMPLE_API_KEY\"\n",
    );
    let (s, _) = env.load();
    assert_eq!(
        s.config.providers["custom"].key_env.as_deref(),
        Some("EXAMPLE_API_KEY")
    );
}

#[test]
fn provider_model_overrides_hold_price_and_context_window() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[providers.custom.models.\"vendor/model\"]\nprice_input = 1.5\nprice_output = 6\ncontext_window = 128000\n",
    );
    let (s, _) = env.load();
    let m = &s.config.providers["custom"].models["vendor/model"];
    let price = m.price.expect("both rates set");
    assert_eq!(price.input, 1.5);
    assert_eq!(price.output, 6.0, "an integer is a valid price");
    assert_eq!(m.context, Some(128_000));
    assert_eq!(price.cache_read, None);
}

#[test]
fn format_under_a_model_override_is_an_unknown_key() {
    let env = Env::new();
    let cfg = env.write_home(
        "config.toml",
        "[providers.custom.models.\"vendor/model\"]\nformat = \"messages\"\nprice_input = 1.0\nprice_output = 2.0\n",
    );
    let (s, sources) = env.load();
    assert!(
        s.warnings.iter().any(|w| w
            == &format!(
                "unknown key providers.custom.models.vendor/model.format in {}",
                cfg.display()
            )),
        "{:?}",
        s.warnings
    );
    let m = &s.config.providers["custom"].models["vendor/model"];
    assert_eq!(m.price.expect("kept").input, 1.0);
    assert!(
        leaves(&s, &sources)
            .iter()
            .all(|l| !(l.key.contains("models") && l.key.ends_with(".format"))),
        "format must stay out of the typed leaves"
    );
}

#[test]
fn a_model_override_with_only_one_price_rate_warns() {
    for rate in ["price_input = 1.5", "price_output = 6"] {
        let env = Env::new();
        let cfg = env.write_home(
            "config.toml",
            &format!("[providers.custom.models.m]\n{rate}\n"),
        );
        let (s, _) = env.load();
        let name = rate.split('=').next().unwrap().trim();
        assert!(
            s.warnings.iter().any(|w| {
                w.contains("providers.custom.models.m")
                    && w.contains(name)
                    && w.contains(&cfg.display().to_string())
                    && w.contains("both price_input and price_output")
            }),
            "{rate}: {:?}",
            s.warnings
        );
        assert!(
            s.config.providers["custom"].models["m"].price.is_none(),
            "{rate} must not invent the missing rate"
        );
    }
}

#[test]
fn mcp_server_keys_all_load() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[mcp.servers.docs]\nenabled = true\ncommand = \"docs-server\"\nargs = [\"--fast\"]\n\
         url = \"https://example.com/mcp\"\ndefault = \"deny\"\nallow = [\"a\"]\nask = [\"b\"]\ndeny = [\"c\"]\n\
         headers = { x = \"1\" }\nenv = { Y = \"2\" }\n",
    );
    let (s, _) = env.load();
    let d = &s.config.mcp.servers["docs"];
    assert!(d.enabled);
    assert_eq!(d.command.as_deref(), Some("docs-server"));
    assert_eq!(d.args, ["--fast"]);
    assert_eq!(d.url.as_deref(), Some("https://example.com/mcp"));
    assert_eq!(format!("{:?}", d.default), "Deny");
    assert_eq!(
        (&d.allow[..], &d.ask[..], &d.deny[..]),
        (
            &["a".to_string()][..],
            &["b".to_string()][..],
            &["c".to_string()][..]
        )
    );
    assert_eq!(d.headers["x"], "1");
    assert_eq!(d.env["Y"], "2");
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
}

#[test]
fn a_server_is_off_until_enabled() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[mcp.servers.docs]\ncommand = \"docs-server\"\n",
    );
    assert!(!env.load().0.config.mcp.servers["docs"].enabled);
}
