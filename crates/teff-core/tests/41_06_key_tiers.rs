//! Every built-in settings key has a tier, a help line, a why and a working example.

use std::collections::BTreeSet;

use teff_core::config::rules::{self, ValueKind};
use teff_core::config::schema::{ConfigFile, Key, Missing, Registry, Tier};

const DATA: &str = include_str!("../src/config/schema/tiers.toml");

const EVERYDAY: [&str; 12] = [
    "workflow.roles.default",
    "workflow.roles.worker",
    "workflow.effort.orchestrator",
    "workflow.effort.implementor",
    "workflow.effort.worker",
    "workflow.effort.reviewer",
    "workflow.effort.utility",
    "workflow.budget.session_usd",
    "local.judge",
    "workflow.preset",
    "workflow.git.commit",
    "general.output_style",
];

const NAMES: [&str; 8] = ["claude", "anthropic", "openai", "gemini", "cursor", "opencode", "copilot", "gpt"];

fn tier_word(key: &Key) -> &'static str {
    key.tier.map(Tier::as_str).unwrap_or("")
}

#[test]
fn no_builtin_key_lacks_a_tier_help_why_or_example() {
    let missing = Registry::builtin().missing();
    let first: Vec<String> = missing.iter().take(10).map(|m| format!("{} ({})", m.path, m.field)).collect();
    assert!(missing.is_empty(), "{} entries missing, first 10: {first:?}", missing.len());
}

#[test]
fn the_everyday_tier_is_exactly_the_twelve_keys() {
    let registry = Registry::builtin();
    let found: BTreeSet<&str> = registry.all().iter().filter(|k| k.tier == Some(Tier::Everyday)).map(|k| k.path).collect();
    let want: BTreeSet<&str> = EVERYDAY.into_iter().collect();
    assert_eq!(found, want);
}

#[test]
fn numeric_and_table_keys_are_file_tier() {
    let registry = Registry::builtin();
    let mut checked = 0;
    for key in registry.all().iter().filter(|k| !EVERYDAY.contains(&k.path)) {
        let numeric = matches!(key.kind.0, ValueKind::Int { .. } | ValueKind::Float { .. } | ValueKind::DurationMs { .. });
        let table = key.path.split('.').any(|s| matches!(s, "price" | "prices" | "weights" | "routing" | "agents"))
            || ["workflow.routing.", "workflow.agents.", "memory.recall."].iter().any(|p| key.path.starts_with(p));
        let want = if numeric || table { Tier::File } else { Tier::Advanced };
        assert_eq!(key.tier, Some(want), "{}", key.path);
        checked += 1;
    }
    assert!(checked > 200, "only {checked} keys checked");
}

#[test]
fn help_and_why_are_one_bounded_line() {
    for key in Registry::builtin().all() {
        let (help, why) = (&key.help, &key.why);
        assert!(!help.trim().is_empty() && !why.trim().is_empty(), "{}: help or why is empty", key.path);
        assert!(help.chars().count() <= 100, "{}: help is {} characters", key.path, help.chars().count());
        assert!(why.chars().count() <= 160, "{}: why is {} characters", key.path, why.chars().count());
        for (field, text) in [("help", help), ("why", why)] {
            assert!(!text.contains('\n') && !text.contains('`'), "{}: {field} has a newline or a backtick", key.path);
        }
        assert_ne!(help, why, "{}: help and why are the same", key.path);
    }
}

#[test]
fn no_text_names_a_vendor_tool_or_model() {
    for key in Registry::builtin().all() {
        for (field, text) in [("tier", tier_word(key)), ("help", &key.help), ("why", &key.why), ("example", &key.example)] {
            assert!(!text.trim().is_empty(), "{}: {field} is empty", key.path);
            let lower = text.to_lowercase();
            for word in lower.split(|c: char| !c.is_alphanumeric()) {
                assert!(!NAMES.contains(&word), "{}: {field} names `{word}`", key.path);
            }
        }
    }
}

/// The dotted path and the value of a single TOML assignment, or why the text is not one; `stop(path)` ends the walk at a table-valued key.
fn assignment(text: &str, stop: impl Fn(&str) -> bool) -> Result<(String, serde_json::Value), String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| format!("not TOML: {e}"))?;
    let (mut segments, mut table) = (Vec::new(), table);
    loop {
        if table.len() != 1 {
            return Err(format!("{} entries, want one assignment", table.len()));
        }
        let (name, value) = table.into_iter().next().ok_or("empty")?;
        segments.push(name);
        let path = segments.join(".");
        match value {
            toml::Value::Table(inner) if !stop(&path) => table = inner,
            value => return Ok((path, serde_json::to_value(&value).map_err(|e| e.to_string())?)),
        }
    }
}

#[test]
fn every_example_parses_and_passes_the_key_rules() {
    let registry = Registry::builtin();
    for key in registry.all() {
        let full_of = |leaf: &str| if key.file == ConfigFile::Workflow { format!("workflow.{leaf}") } else { leaf.to_string() };
        let table_key = |leaf: &str| registry.get(&full_of(leaf)).is_some_and(|k| k.range == Some("table"));
        let (leaf, value) = assignment(&key.example, table_key).unwrap_or_else(|e| panic!("{}: example {:?}: {e}", key.path, key.example));
        let full = if key.file == ConfigFile::Workflow { format!("workflow.{leaf}") } else { leaf };
        let found = registry.get(&full).unwrap_or_else(|| panic!("{}: example path {full} is no key", key.path));
        assert_eq!(found.path, key.path, "{}: example names {full}", key.path);
        rules::check(&full, &value).unwrap_or_else(|e| panic!("{}: example {:?} fails the rules: {e}", key.path, key.example));
    }
}

#[test]
fn the_data_file_has_one_entry_per_key_in_order() {
    let registry = Registry::builtin();
    let tables = DATA.lines().filter(|l| l.trim() == "[[key]]").count();
    assert_eq!(tables, registry.all().len(), "[[key]] tables in tiers.toml");
    let table: toml::Table = toml::from_str(DATA).expect("tiers.toml is TOML");
    let entries = table.get("key").and_then(toml::Value::as_array).cloned().unwrap_or_default();
    let paths: Vec<&str> = entries.iter().filter_map(|e| e.get("path").and_then(toml::Value::as_str)).collect();
    let want: Vec<&str> = registry.all().iter().map(|k| k.path).collect();
    assert_eq!(paths.len(), want.len(), "entries with a path");
    for (at, (got, want)) in paths.iter().zip(&want).enumerate() {
        assert_eq!(got, want, "entry {at}");
    }
}

#[test]
fn a_key_added_without_text_is_caught() {
    let mut keys = Registry::builtin().all().to_vec();
    keys.push(Key::config("x.new", ValueKind::Bool, "a key with no text"));
    let want: Vec<Missing> = ["tier", "help", "why", "example"].into_iter().map(|field| Missing { path: "x.new".into(), field }).collect();
    assert_eq!(Registry::from_keys(keys).missing(), want);
}
