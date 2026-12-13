//! 20/03: the key registry, the rules table derived from it, the defaults texts and the presets.

use std::collections::HashSet;

use serde_json::Value;
use teff_core::config::schema::{ConfigFile, Enforce, Registry, Strict, presets};
use teff_core::config::{
    Config, DEFAULT_CONFIG_TOML, DEFAULT_WORKFLOW_JSON, Workflow, is_trusted_surface, rules,
};

/// Non-empty leaves of a JSON document as `(dotted path, value)`; an array is one leaf.
fn leaves(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                leaves(&path, v, out);
            }
        }
        Value::Null => {}
        Value::Array(a) if a.is_empty() => {}
        other => out.push((prefix.to_string(), other.clone())),
    }
}

fn leaves_of(prefix: &str, v: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    leaves(prefix, v, &mut out);
    out
}

/// Whether a TOML default and a JSON value are the same value.
fn same(t: &toml::Value, j: &Value) -> bool {
    match (t, j) {
        (toml::Value::Integer(a), Value::Number(b)) => b.as_i64() == Some(*a) || b.as_f64() == Some(*a as f64),
        (toml::Value::Float(a), Value::Number(b)) => b.as_f64() == Some(*a),
        (toml::Value::Boolean(a), Value::Bool(b)) => a == b,
        (toml::Value::String(a), Value::String(b)) => a == b,
        (toml::Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y)),
        _ => false,
    }
}

fn registry() -> &'static Registry {
    Registry::shared()
}

/// The v0.1 defaults as leaves keyed the way the registry keys them.
fn v01_default_leaves() -> Vec<(String, Value)> {
    let mut all = leaves_of("", &serde_json::to_value(Config::default()).unwrap());
    all.extend(leaves_of("workflow", &serde_json::to_value(Workflow::default()).unwrap()));
    all
}

#[test]
fn every_v01_key_is_registered_with_its_v01_default() {
    let mut bad = Vec::new();
    let all = v01_default_leaves();
    assert!(all.len() > 60, "{}", all.len());
    for (path, value) in &all {
        match registry().get(path).and_then(|k| k.default.as_ref()) {
            Some(d) if same(d, value) => {}
            other => bad.push(format!("{path}: registry {other:?}, v0.1 {value}")),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn the_defaults_texts_agree_with_the_registry() {
    // [judge] ships commented out; read those lines as set.
    let mut in_judge = false;
    let mut text = String::new();
    for line in DEFAULT_CONFIG_TOML.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            in_judge = t.starts_with("[judge]");
        }
        let commented_key = t.strip_prefix("# ").filter(|r| r.split_whitespace().nth(1) == Some("="));
        text.push_str(if in_judge { commented_key.unwrap_or(line) } else { line });
        text.push('\n');
    }
    let config: toml::Table = toml::from_str(&text).unwrap();
    let workflow: Value = serde_json::from_str(DEFAULT_WORKFLOW_JSON).unwrap();
    let mut all = leaves_of("", &serde_json::to_value(&config).unwrap());
    all.extend(leaves_of("workflow", &workflow));
    assert!(all.len() > 60, "{}", all.len());
    let mut bad = Vec::new();
    for (path, value) in &all {
        match registry().get(path).and_then(|k| k.default.as_ref()) {
            Some(d) if same(d, value) => {}
            other => bad.push(format!("{path}: registry {other:?}, text {value}")),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // the judge keys really were read
    assert!(all.iter().any(|(p, _)| p == "judge.timeout_ms"));
}

#[test]
fn paths_are_unique_and_every_default_passes_its_own_rule() {
    let mut seen = HashSet::new();
    for k in registry().all() {
        assert!(seen.insert(k.path), "{} is registered twice", k.path);
        assert_eq!(k.path.starts_with("workflow."), k.file == ConfigFile::Workflow, "{}", k.path);
        assert!(!k.doc.is_empty(), "{} has no doc", k.path);
        if let Some(d) = &k.default {
            let json = serde_json::to_value(d).unwrap();
            rules::check(k.path, &json).unwrap_or_else(|e| panic!("default of {}: {e}", k.path));
        }
    }
}

#[test]
fn the_rules_table_is_built_from_the_registry() {
    assert_eq!(rules::RULES.len(), registry().all().len());
    for (rule, key) in rules::RULES.iter().zip(registry().all()) {
        assert_eq!((rule.key, rule.kind), (key.path, key.kind.0));
    }
    for k in registry().all() {
        assert_eq!(rules::rule(k.path).unwrap().kind, k.kind.0, "{}", k.path);
    }
    assert!(rules::rule("local.threads").is_none() && rules::rule("workflow.roles").is_none());
}

#[test]
fn keys_that_had_no_row_have_one() {
    for key in [
        "workflow.git.base",
        "workflow.git.branch.feature",
        "workflow.git.branch.docs",
        "workflow.git.protect",
        "workflow.git.kinds.unit",
        "workflow.mcp.worker",
        "workflow.checks.test",
        "workflow.checks.typecheck",
        "workflow.checks.lint",
        "workflow.checks.security.disable",
        "workflow.version",
        "workflow.preset",
        "workflow.policy.default_enforce",
        "workflow.policy.lock",
        "workflow.merge.append",
        "workflow.vars.anything",
        "memory.unfiltered_max",
        "context.stub_after_turns",
        "plan.judge_wait_ms",
    ] {
        assert!(registry().get(key).is_some(), "{key}");
        assert!(rules::rule(key).is_some(), "{key}");
    }
}

#[test]
fn review_when_and_budget_unpriced_are_choices() {
    let kind = |key: &str| rules::rule(key).unwrap().kind;
    assert_eq!(kind("workflow.review.when"), rules::ValueKind::Choice(&["per_task", "per_wave", "per_plan", "off"]));
    assert_eq!(kind("workflow.budget.unpriced"), rules::ValueKind::Choice(&["warn", "block"]));
    for ok in ["per_task", "per_wave", "per_plan", "off"] {
        assert!(rules::check("workflow.review.when", &serde_json::json!(ok)).is_ok(), "{ok}");
    }
    assert!(rules::check("workflow.review.when", &serde_json::json!("sometimes")).is_err());
    assert!(rules::check("workflow.budget.unpriced", &serde_json::json!("explode")).is_err());
}

#[test]
fn the_version_preset_and_policy_rows_are_the_spec_ones() {
    let v = registry().get("workflow.version").unwrap();
    assert_eq!(v.kind.0, rules::ValueKind::Int { min: 1, max: 2 });
    assert_eq!(v.file, ConfigFile::Workflow);
    let p = registry().get("workflow.preset").unwrap();
    let rules::ValueKind::Choice(options) = p.kind.0 else { panic!("workflow.preset is not a choice") };
    assert!(presets::names().iter().all(|n| options.contains(n)), "{options:?}");
    assert_eq!(p.default, Some(toml::Value::String("classic".into())), "classic is the effective default");
    assert_eq!(presets::DEFAULT_PRESET, "classic");
    let d = registry().get("workflow.policy.default_enforce").unwrap();
    assert_eq!(d.kind.0, rules::ValueKind::Choice(&["off", "warn", "block"]));
    assert_eq!(d.default, Some(toml::Value::String("warn".into())));
    assert!(d.enforce && d.lockable && d.strict == Strict::Enforce);
    assert_eq!(registry().get_in(ConfigFile::Workflow, "policy.default_enforce").map(|k| k.path), Some(d.path));
    assert!(registry().get_in(ConfigFile::Config, "policy.default_enforce").is_none());
}

#[test]
fn judge_mode_refuses_the_old_scripted_name_and_unfiltered_max_lives_in_config_toml() {
    assert!(rules::check("judge.mode", &serde_json::json!("laya")).is_err());
    assert_eq!(registry().get("memory.unfiltered_max").unwrap().file, ConfigFile::Config);
}

#[test]
fn lockable_means_a_strict_direction_and_free_text_is_never_lockable() {
    for k in registry().all() {
        assert_eq!(k.lockable, k.strict != Strict::None, "{}", k.path);
        if k.enforce {
            assert_eq!(k.strict, Strict::Enforce, "{}", k.path);
            let rules::ValueKind::Choice(options) = k.kind.0 else { panic!("{} is not a choice", k.path) };
            assert!(options.iter().all(|o| Enforce::parse(o).is_some()), "{}", k.path);
        }
        if k.kind.0 == rules::ValueKind::Text {
            assert!(!k.lockable || matches!(k.strict, Strict::Subset | Strict::Superset), "{} is free text", k.path);
        }
        if let rules::ValueKind::Choice(options) = k.kind.0 {
            if k.lockable {
                assert!(matches!(k.strict, Strict::Enforce | Strict::Order(_)), "{} is a lockable choice without Enforce or Order", k.path);
            }
            if let Strict::Order(order) = k.strict {
                let ranked: Vec<&str> = order.iter().flat_map(|entry| entry.split('|')).collect();
                assert!(ranked.iter().all(|v| options.contains(v)), "{} ranks a value that is not a choice", k.path);
                assert!(options.iter().all(|o| ranked.contains(o)), "{} has an unranked choice", k.path);
            }
        }
        if k.template {
            assert_eq!(k.kind.0, rules::ValueKind::Text, "{}", k.path);
        }
    }
    assert!(Enforce::Off < Enforce::Warn && Enforce::Warn < Enforce::Block);
}

#[test]
fn the_trust_flag_matches_the_trusted_surface() {
    for k in registry().all() {
        assert_eq!(k.trust, is_trusted_surface(k.path), "{}", k.path);
    }
}

#[test]
fn the_schema_table_lists_every_key_plain_and_as_markdown() {
    let plain = registry().render(false);
    let md = registry().render(true);
    assert_eq!(plain.lines().count(), registry().all().len() + 1);
    assert_eq!(md.lines().count(), registry().all().len() + 2);
    assert!(md.starts_with("| key | type | default | range | file | lockable | template | doc |\n|---|---|---|---|---|---|---|---|\n"));
    for k in registry().all() {
        assert!(plain.contains(k.path) && md.contains(&format!("| {} |", k.path)), "{}", k.path);
    }
    // a choice's bars do not split the Markdown cell
    assert!(md.contains("off\\|warn\\|block"));
    assert!(md.contains("| workflow.toml |") && md.contains("| config.toml |"));
}

#[test]
fn every_preset_validates_against_the_registry() {
    let all = presets::all().unwrap();
    assert_eq!(all.iter().map(|p| p.name.to_string()).collect::<Vec<_>>(), ["classic", "standard", "solo", "strict", "docs"]);
    assert_eq!(presets::names(), ["classic", "standard", "solo", "strict", "docs"]);
    for p in &all {
        assert!(!p.values().is_empty(), "{} sets nothing", p.name);
        let problems = p.validate(registry());
        assert!(problems.is_empty(), "{problems:?}");
    }
}

#[test]
fn a_preset_with_an_unknown_key_or_a_bad_value_does_not_validate() {
    let mut p = presets::load("standard").unwrap();
    p.workflow.insert("no_such_key".into(), toml::Value::Boolean(true));
    p.config.insert("judge".into(), toml::Value::Table(toml::Table::from_iter([("mode".to_string(), toml::Value::String("maybe".into()))])));
    let problems = p.validate(registry()).join("\n");
    assert!(problems.contains("unknown key workflow.no_such_key"), "{problems}");
    assert!(problems.contains("judge.mode must be one of"), "{problems}");
    assert!(presets::load("nope").is_err());
}

fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, o) => *b = o.clone(),
    }
}

#[test]
fn the_classic_preset_equals_the_v01_defaults() {
    let none = presets::load("classic").unwrap();
    let mut c = serde_json::to_value(Config::default()).unwrap();
    merge(&mut c, &serde_json::to_value(&none.config).unwrap());
    assert_eq!(serde_json::from_value::<Config>(c).unwrap(), Config::default());
    let mut w = serde_json::to_value(Workflow::default()).unwrap();
    merge(&mut w, &serde_json::to_value(&none.workflow).unwrap());
    assert_eq!(serde_json::from_value::<Workflow>(w).unwrap(), Workflow::default());
    // keys the typed structs do not hold (policy) are held to the registry default instead
    for v in none.values() {
        let key = registry().get(&v.path).unwrap();
        assert_eq!(key.default.as_ref(), Some(&v.value), "{}", v.path);
    }
}

#[test]
fn the_presets_differ_as_section_4_4_says() {
    let get = |name: &str, path: &str| {
        presets::load(name).unwrap().values().into_iter().find(|v| v.path == path).map(|v| v.value.to_string())
    };
    let s = |v: &str| Some(format!("\"{v}\""));
    assert_eq!(get("standard", "workflow.review.when"), s("per_wave"));
    assert_eq!(get("solo", "workflow.review.when"), s("per_task"));
    assert_eq!(get("strict", "workflow.review.when"), s("per_wave"));
    assert_eq!(get("docs", "workflow.review.when"), s("per_plan"));
    assert_eq!(get("strict", "workflow.checks.test_at_end"), s("full"));
    assert_eq!(get("docs", "workflow.checks.test_at_end"), s("off"));
    assert_eq!(get("strict", "workflow.review.diff_check"), s("block"));
    assert_eq!(get("solo", "workflow.git.push"), s("never"));
    assert_eq!(get("strict", "judge.mode"), s("off"));
    assert_eq!(get("standard", "judge.mode"), s("auto"));
    assert_eq!(get("strict", "workflow.policy.default_enforce"), s("block"));
    assert_eq!(get("standard", "workflow.policy.default_enforce"), s("warn"));
}

#[test]
fn no_preset_sets_a_locked_enforcement_key_below_the_classic_preset_except_where_the_plan_says() {
    let none = presets::load("classic").unwrap().values();
    for p in presets::all().unwrap() {
        for v in p.values() {
            // Agent entries are not registry keys; the mailbox keys under this prefix have one dot and are.
            if v.path.strip_prefix("workflow.agents.").is_some_and(|rest| rest.matches('.').count() >= 2) {
                continue;
            }
            let key = registry().get(&v.path).unwrap();
            if key.strict != Strict::Enforce || p.name == "docs" {
                continue;
            }
            let base = none.iter().find(|n| n.path == v.path).and_then(|n| n.value.as_str()).and_then(Enforce::parse);
            let level = v.value.as_str().and_then(Enforce::parse);
            assert!(level >= base, "{} weakens {}", p.name, v.path);
        }
    }
}
