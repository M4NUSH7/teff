//! 46-07b: the sixteen removed keys are gone from the registry, the readers, the presets and the menus, and a file that holds one fails to load with its replacement named.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::path::Path;

use teff_core::commands::settings_index;
use teff_core::config::removed::{self, TABLE, find};
use teff_core::config::schema::{Registry, presets};
use teff_core::config::{ConfigError, migrate};
use teff_core::hookrun::HookRunner;
use teff_core::hooks::{Hook, HookDecision, HookEvent};
use teff_core::protocol::{CallId, Event, OutputStyle, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

/// The deviation note of the table.
const DEVIATION: &str = "set deviation in the agent file";

/// Each removed key as a file holds it: the concrete key, a workflow file with only that key, and what the refusal must name.
const KEYS: [(&str, &str, &str); 16] = [
    ("workflow.output_style", "output_style = \"descriptive\"\n", "general.output_style"),
    ("workflow.budget.on_limit", "[budget]\non_limit = \"pause\"\n", "the run pauses at the limit"),
    ("workflow.hooks.event", "[[hooks]]\nevent = \"pre_tool\"\n", "hooks.event"),
    ("workflow.hooks.match", "[[hooks]]\nmatch = \"shell(*)\"\n", "hooks.match"),
    ("workflow.hooks.run", "[[hooks]]\nrun = \"echo hi\"\n", "hooks.run"),
    ("workflow.hooks.timeout_ms", "[[hooks]]\ntimeout_ms = 2000\n", "hooks.timeout_ms"),
    ("workflow.hooks.fail_closed", "[[hooks]]\nfail_closed = true\n", "hooks.fail_closed"),
    ("workflow.cache.anthropic.enabled", "[cache.anthropic]\nenabled = true\n", "cache.enabled"),
    ("workflow.cache.anthropic.ttl", "[cache.anthropic]\nttl = \"1h\"\n", "cache.ttl"),
    ("workflow.cache.anthropic.breakpoints", "[cache.anthropic]\nbreakpoints = \"auto\"\n", "cache.breakpoints"),
    ("workflow.cache.anthropic.min_prefix_tokens", "[cache.anthropic]\nmin_prefix_tokens = 1000\n", "cache.min_prefix_tokens"),
    ("workflow.subagents.max", "[subagents]\nmax = 8\n", "subagents.max"),
    ("workflow.deviation.require_reason", "[deviation]\nrequire_reason = \"warn\"\n", DEVIATION),
    ("workflow.deviation.on_unapproved", "[deviation]\non_unapproved = \"refuse\"\n", DEVIATION),
    ("workflow.deviation.stop_after", "[deviation]\nstop_after = 3\n", DEVIATION),
    ("workflow.deviation.main_contract", "[deviation]\nmain_contract = false\n", DEVIATION),
];

/// What a source file may not contain: each removed key, the families with their trailing dot.
const NEEDLES: [&str; 6] = [
    "workflow.output_style",
    "workflow.budget.on_limit",
    "workflow.hooks.",
    "workflow.cache.",
    "workflow.subagents.max",
    "workflow.deviation.",
];

#[test]
fn registry_has_none_of_the_sixteen() {
    let registry = Registry::shared();
    for (key, _, _) in KEYS {
        assert!(registry.get(key).is_none(), "{key} still has a registry row");
    }
    for entry in TABLE {
        assert!(registry.all().iter().all(|row| row.path != entry.key), "{} still has a registry row", entry.key);
    }
    // The replacements stay: removing a row must not take its replacement along.
    for entry in TABLE {
        if let Some(to) = entry.to {
            assert!(registry.get(to).is_some(), "{} is gone but so is its replacement {to}", entry.key);
        }
    }
}

#[test]
fn each_removed_key_fails_with_its_replacement() {
    for (key, text, expected) in KEYS {
        let env = config_common::Env::new();
        env.global_toml(text);
        let err = match env.try_load() {
            Ok(_) => panic!("{key}: a workflow file holding it still loads"),
            Err(err) => err,
        };
        let message = err.to_string();
        assert!(matches!(err, ConfigError::Removed { .. }), "{key}: not a Removed error: {message}");
        assert!(message.contains(key), "{key}: the message does not name the key: {message}");
        assert!(message.contains(expected), "{key}: the message does not name `{expected}`: {message}");
        assert!(message.contains("teff config upgrade"), "{key}: the message does not name the command: {message}");
    }
}

#[test]
fn presets_still_parse() {
    let all = presets::all().unwrap_or_else(|e| panic!("a preset does not parse: {e}"));
    assert_eq!(all.len(), 5, "the five presets");
    for preset in &all {
        for value in preset.values() {
            assert!(find(&value.path).is_none(), "preset {} still sets {}", preset.name, value.path);
        }
        let problems = preset.validate(Registry::shared());
        assert!(problems.is_empty(), "preset {}: {problems:?}", preset.name);
        let text = presets::text(&preset.name).expect("the text of a preset");
        let checked = removed::check(Path::new("workflow.toml"), text, true);
        assert!(checked.is_ok(), "preset {} holds a removed key: {checked:?}", preset.name);
    }
}

/// Every file under `dir` is read; returns how many were, and adds a line to `hits` for each needle found.
fn scan(dir: &Path, hits: &mut Vec<String>) -> usize {
    let mut files = 0;
    for entry in std::fs::read_dir(dir).expect("read the source folder") {
        let path = entry.expect("a folder entry").path();
        if path.is_dir() {
            files += scan(&path, hits);
            continue;
        }
        let shown = path.to_string_lossy().replace('\\', "/");
        if shown.ends_with("/config/removed.rs") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        files += 1;
        for (n, line) in text.lines().enumerate() {
            if NEEDLES.iter().any(|needle| line.contains(needle)) {
                hits.push(format!("{shown}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    files
}

#[test]
fn no_source_mentions_a_removed_key() {
    let mut hits = Vec::new();
    let files = scan(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut hits);
    assert!(files > 100, "the scan read only {files} files");
    assert!(hits.is_empty(), "removed keys named outside config/removed.rs:\n{}", hits.join("\n"));
}

#[test]
fn migrate_emits_no_removed_key() {
    let env = config_common::Env::new();
    let json = std::fs::read_to_string(config_common::fixture("migrate/solo-dev/workflow.json")).expect("the solo-dev fixture");
    env.write_home("workflow.json", &json);
    let plan = migrate::plan(env.home.root()).expect("the fixture converts");
    let converted = &plan.converted.toml;
    let checked = removed::check(Path::new("workflow.toml"), converted, true);
    assert!(checked.is_ok(), "the converted file holds a removed key: {checked:?}\n{converted}");
    assert!(!converted.contains("on_limit"), "budget.on_limit is dropped: {converted}");
    assert!(plan.converted.notes.iter().any(|n| n.contains("on_limit")), "a note says on_limit was dropped: {:?}", plan.converted.notes);
}

#[test]
fn settings_index_lists_none() {
    let mut hits: Vec<(u8, String)> = settings_index::all()
        .into_iter()
        .filter_map(|s| settings_index::rank(&s, "output_style", "").map(|tier| (tier, s.key)))
        .collect();
    hits.sort();
    assert_eq!(hits.first().map(|(_, key)| key.as_str()), Some("general.output_style"), "the best match for `output_style`: {hits:?}");
    assert!(hits.iter().all(|(_, key)| key != "workflow.output_style"), "{hits:?}");
    for setting in settings_index::all() {
        assert!(find(&setting.key).is_none(), "the index lists the removed key {}", setting.key);
    }
    for (key, _, _) in settings_index::HAND {
        assert!(find(key).is_none(), "HAND holds an entry for the removed key {key}");
    }
}

#[test]
fn enforced_is_true() {
    assert!(std::hint::black_box(removed::ENFORCED), "the loader still accepts the removed keys");
}

#[test]
fn subagent_cap_reads_the_new_key() {
    let env = config_common::Env::new();
    env.write_home("config.toml", "[subagents]\nmax = 2\n");
    let (settings, _) = env.load();
    assert_eq!(settings.config.subagents.max, 2, "the cap the manager is built with is `subagents.max` of config.toml");
    assert!(Registry::shared().get("workflow.subagents.max").is_none(), "no second key sets it");
}

#[tokio::test]
async fn hooks_run_from_config_table() {
    let script = if cfg!(windows) { "deny.ps1" } else { "deny.sh" };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks").join(script);
    let run = path.display().to_string().replace('\\', "/");
    let env = config_common::Env::new();
    env.write_home("config.toml", &format!("[[hooks]]\nevent = \"pre_tool\"\nmatch = \"shell\"\nrun = \"{run}\"\ntimeout_ms = 8000\n"));
    let (settings, _) = env.load();
    assert_eq!(settings.config.hooks.len(), 1, "the [[hooks]] entry of config.toml is loaded");
    let runner = HookRunner::new(settings.config.hooks, env.root().to_path_buf(), None);
    let event = HookEvent::PreTool {
        session: SessionId("sess".into()),
        turn: 1,
        call: CallId("call".into()),
        role: Role::Orchestrator,
        tool: "shell".into(),
        input: serde_json::json!({"x": 1}),
    };
    let reply = runner.run(&event).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny), "the hook ran on its event");
}

#[tokio::test]
async fn output_style_reads_general_key() {
    let env = commands_common::Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[general]\noutput_style = \"descriptive\"\n").unwrap();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    let (_, events) = commands_common::start(&mut front).await;
    let style = events.iter().find_map(|e| match e {
        Event::SessionStarted { output_style, .. } => Some(*output_style),
        _ => None,
    });
    assert_eq!(style, Some(OutputStyle::Descriptive), "the style in force is `general.output_style`");
    commands_common::finish(front, handle).await;
}
