//! `config::cache`: the four levels per key, the built-in policy per agent type, the files they
//! load from, and the rules that guard them.

use crate::config_common;

use config_common::Env;
use teff_core::config::cache::{
    self, Breakpoints, CacheLayers, CachePolicy, CacheSource, resolve, resolve_default,
};
use teff_core::config::{self, CacheSettings, Role, Target};
use teff_provider::CacheTtl;

const ROLES: [Role; 5] = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility];

#[test]
fn built_in_policy_per_agent_type() {
    let on = |ttl| CachePolicy {
        enabled: true,
        ttl,
        breakpoints: Breakpoints::Auto,
        min_prefix_tokens: None,
    };
    assert_eq!(CachePolicy::builtin(Role::Orchestrator), on(CacheTtl::OneHour));
    for role in [Role::Implementor, Role::Worker, Role::Reviewer] {
        assert_eq!(CachePolicy::builtin(role), on(CacheTtl::FiveMinutes), "{role}");
    }
    assert_eq!(
        CachePolicy::builtin(Role::Utility),
        CachePolicy {
            enabled: false,
            ..on(CacheTtl::FiveMinutes)
        }
    );
    // Nothing set anywhere: every value built-in.
    for role in ROLES {
        let r = resolve(&CacheLayers::default(), role);
        assert_eq!(r.policy, CachePolicy::builtin(role));
        assert_eq!(r.sources, [CacheSource::BuiltIn; 4]);
    }
    assert_eq!(resolve_default(&CacheLayers::default()).policy, CachePolicy::DEFAULT);
}

/// One distinct value per level, for one key.
fn level_settings(level: usize, key: usize) -> CacheSettings {
    let mut s = CacheSettings::default();
    match key {
        0 => s.enabled = Some(level.is_multiple_of(2)),
        1 => s.ttl = Some(if level.is_multiple_of(2) { "1h" } else { "5m" }.into()),
        2 => s.breakpoints = Some(["tools", "tools+system", "off", "auto"][level].into()),
        _ => s.min_prefix_tokens = Some(100 * (level as u64 + 1)),
    }
    s
}

/// The layers with `key` set at `from` and at every level below it.
fn layers_from(from: usize, key: usize, agent: &str) -> CacheLayers {
    let mut l = CacheLayers::default();
    for level in from..4 {
        let s = level_settings(level, key);
        match level {
            0 => {
                l.agent_project.insert(agent.into(), s);
            }
            1 => {
                l.agent_global.insert(agent.into(), s);
            }
            2 => l.project = s,
            _ => l.global = s,
        }
    }
    l
}

fn value_of(p: &CachePolicy, key: usize) -> String {
    match key {
        0 => p.enabled.to_string(),
        1 => cache::ttl_str(p.ttl).to_string(),
        2 => p.breakpoints.as_str().to_string(),
        _ => format!("{:?}", p.min_prefix_tokens),
    }
}

fn expected(level: usize, key: usize) -> String {
    let s = level_settings(level, key);
    match key {
        0 => s.enabled.unwrap().to_string(),
        1 => s.ttl.unwrap(),
        2 => s.breakpoints.unwrap(),
        _ => format!("{:?}", s.min_prefix_tokens),
    }
}

#[test]
fn each_level_wins_over_every_level_below_it_per_key() {
    let sources = [CacheSource::AgentProject, CacheSource::AgentGlobal, CacheSource::Project, CacheSource::Global];
    for role in ROLES {
        for key in 0..4 {
            for (from, source) in sources.iter().enumerate() {
                let r = resolve(&layers_from(from, key, role.as_str()), role);
                assert_eq!(value_of(&r.policy, key), expected(from, key), "{role} key {key} level {from}");
                assert_eq!(r.sources[key], *source, "{role} key {key} level {from}");
                for (other, source) in r.sources.iter().enumerate().filter(|(k, _)| *k != key) {
                    assert_eq!(*source, CacheSource::BuiltIn, "{role} key {other} untouched");
                }
            }
        }
    }
    // Another agent type's entry is not this one's.
    let r = resolve(&layers_from(0, 1, "worker"), Role::Reviewer);
    assert_eq!(r.sources[1], CacheSource::Project);
    // The default row sees only the config.toml levels.
    let d = resolve_default(&layers_from(0, 2, "worker"));
    assert_eq!(d.policy.breakpoints, Breakpoints::Off);
    assert_eq!(d.sources[2], CacheSource::Project);
}

#[test]
fn the_four_files_load_and_merged_settings_agree() {
    let env = Env::new();
    env.write_home("config.toml", "[cache]\nttl = \"1h\"\nmin_prefix_tokens = 4096\n");
    env.write_project(".teff/config.toml", "[cache]\nbreakpoints = \"tools\"\n");
    env.write_home("workflow.json", r#"{"cache": {"worker": {"enabled": false, "breakpoints": "tools+system"}}}"#);
    env.write_project(".teff/workflow.json", r#"{"cache": {"worker": {"ttl": "5m"}}}"#);
    let layers = cache::layers(&env.home, env.root()).unwrap();
    assert_eq!(layers.global.ttl.as_deref(), Some("1h"));
    assert_eq!(layers.project.breakpoints.as_deref(), Some("tools"));
    assert_eq!(layers.agent_global["worker"].enabled, Some(false));
    assert_eq!(layers.agent_project["worker"].ttl.as_deref(), Some("5m"));

    let worker = resolve(&layers, Role::Worker);
    assert_eq!(
        worker.policy,
        CachePolicy {
            enabled: false,
            ttl: CacheTtl::FiveMinutes,
            breakpoints: Breakpoints::ToolsSystem,
            min_prefix_tokens: Some(4096),
        }
    );
    assert_eq!(
        worker.sources,
        [CacheSource::AgentGlobal, CacheSource::AgentProject, CacheSource::AgentGlobal, CacheSource::Global]
    );
    let reviewer = resolve(&layers, Role::Reviewer);
    assert_eq!(reviewer.policy.ttl, CacheTtl::OneHour);
    assert_eq!(reviewer.policy.breakpoints, Breakpoints::Tools);
    assert_eq!(reviewer.sources, [CacheSource::BuiltIn, CacheSource::Global, CacheSource::Project, CacheSource::Global]);

    let (settings, _) = env.load();
    assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
    for role in ROLES {
        assert_eq!(cache::policy(&settings, role), resolve(&layers, role).policy, "{role}");
    }
}

#[test]
fn values_outside_the_rules_are_warned_at_load_and_ignored() {
    let env = Env::new();
    env.write_home("config.toml", "[cache]\nttl = \"2h\"\nmin_prefix_tokens = 2000000\n");
    env.write_home(
        "workflow.json",
        r#"{"cache": {"worker": {"breakpoints": "everywhere"}, "intern": {"ttl": "1h"}}}"#,
    );
    let (settings, _) = env.load();
    let w = settings.warnings.join("\n");
    assert!(w.contains("cache.ttl must be one of 5m, 1h"), "{w}");
    assert!(w.contains("cache.min_prefix_tokens must be a whole number between 0 and 1000000"), "{w}");
    assert!(w.contains("workflow.cache.worker.breakpoints must be one of auto, tools, tools+system, off"), "{w}");
    assert!(w.contains("unknown key cache.intern"), "{w}");
    assert_eq!(settings.warnings.len(), 4, "{w}");
    assert!(!settings.workflow.cache.contains_key("intern"));
    for role in ROLES {
        assert_eq!(cache::policy(&settings, role), CachePolicy::builtin(role), "{role}");
    }
}

#[test]
fn teff_config_refuses_values_outside_the_rules_and_writes_nothing() {
    let env = Env::new();
    // The unknown cache role below is refused by the version 1 file, so start from one.
    let v1 = env.write_home("workflow.json", r#"{"version": 1}"#);
    for (key, value, message) in [
        ("cache.ttl", "2h", "cache.ttl must be one of 5m, 1h"),
        ("cache.breakpoints", "all", "must be one of auto, tools, tools+system, off"),
        ("cache.enabled", "maybe", "expected a boolean"),
        ("cache.min_prefix_tokens", "2000000", "between 0 and 1000000"),
        ("workflow.cache.worker.ttl", "10m", "workflow.cache.worker.ttl must be one of 5m, 1h"),
    ] {
        let err = config::set(&env.home, &env.project, key, value, Target::Global).unwrap_err();
        assert!(err.to_string().contains(message), "{key}: {err}");
    }
    let err = config::set(&env.home, &env.project, "workflow.cache.intern.ttl", "1h", Target::Global).unwrap_err();
    assert!(err.to_string().contains("unknown key"), "{err}");
    assert!(!env.home.config_toml().exists() && std::fs::read_to_string(&v1).unwrap() == r#"{"version": 1}"#, "nothing written");

    config::set(&env.home, &env.project, "cache.ttl", "1h", Target::Project).unwrap();
    config::set(&env.home, &env.project, "workflow.cache.orchestrator.min_prefix_tokens", "2048", Target::Global).unwrap();
    let (settings, sources) = env.load();
    assert_eq!(settings.config.cache.ttl.as_deref(), Some("1h"));
    assert_eq!(settings.workflow.cache["orchestrator"].min_prefix_tokens, Some(2048));
    assert!(sources.of("cache.ttl").ends_with("config.toml"));
}

#[test]
fn clear_removes_one_agent_type_or_the_config_table() {
    let env = Env::new();
    let wf = env.write_home("workflow.json", r#"{"version": 1, "cache": {"worker": {"ttl": "1h"}, "reviewer": {"ttl": "1h"}}}"#);
    let cfg = env.write_project(".teff/config.toml", "# kept\n[general]\nupdate_check = false\n\n[cache]\nttl = \"1h\"\n");
    assert_eq!(cache::clear(&env.home, &env.project, Some("worker"), Target::Global).unwrap(), Some(wf.clone()));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&wf).unwrap()).unwrap();
    assert!(v["cache"].get("worker").is_none() && v["cache"].get("reviewer").is_some(), "{v}");
    assert_eq!(cache::clear(&env.home, &env.project, Some("worker"), Target::Global).unwrap(), None, "nothing left");
    cache::clear(&env.home, &env.project, Some("reviewer"), Target::Global).unwrap();
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&wf).unwrap()).unwrap();
    assert!(v.get("cache").is_none(), "an empty table goes too: {v}");

    assert_eq!(cache::clear(&env.home, &env.project, None, Target::Project).unwrap(), Some(cfg.clone()));
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("# kept") && text.contains("update_check = false") && !text.contains("[cache]"), "{text}");
    assert_eq!(cache::clear(&env.home, &env.project, None, Target::Global).unwrap(), None, "no global file");
}
