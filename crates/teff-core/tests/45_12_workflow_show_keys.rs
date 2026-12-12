//! `teff workflow show` and `teff workflow keys`: the resolved workflow with the layer of each value, and the key reference from the registry.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use config_common::{Env, row};
use serde_json::Value;
use teff_core::config::rules::ValueKind;
use teff_core::config::schema::{Key, Registry, Strict, presets};
use teff_core::workflow::show_cmd::{Format, keys, keys_of, show};

fn lines_of(env: &Env) -> Vec<String> {
    let (settings, sources) = env.load();
    let report = show(&settings, &sources);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    report.lines
}

fn line_for<'a>(lines: &'a [String], key: &str) -> &'a String {
    lines.iter().find(|l| l.starts_with(key)).unwrap_or_else(|| panic!("no line for {key}: {lines:?}"))
}

fn json_keys() -> Value {
    serde_json::from_str(&keys(Format::Json)).unwrap_or_else(|e| panic!("keys --json is not JSON: {e}"))
}

#[test]
fn show_lists_values_with_their_layer() {
    let env = Env::new();
    let path = env.global_toml("version = 2\n[review]\nwhen = \"per_wave\"\n");
    let lines = lines_of(&env);

    let set = line_for(&lines, "workflow.review.when");
    assert!(set.contains("per_wave"), "{set}");
    assert!(set.ends_with(&format!("[global {}:3]", path.display())), "{set}");

    let default = line_for(&lines, "workflow.gate.max_replans");
    assert!(default.starts_with("workflow.gate.max_replans = 2"), "{default}");
    assert!(default.ends_with("[builtin]"), "{default}");

    let listed: Vec<&str> = lines
        .iter()
        .take_while(|l| l.as_str() != "off:")
        .filter(|l| l.starts_with("workflow.") || l.starts_with("hooks."))
        .filter_map(|l| l.split(" = ").next())
        .map(str::trim_end)
        .collect();
    assert!(listed.len() > 10 && listed.is_sorted(), "the values are sorted by key: {listed:?}");
}

#[test]
fn show_names_the_preset_and_the_legacy_note() {
    let env = Env::new();
    env.global_toml("preset = \"mine\"\n");
    env.write_home("workflows/mine.toml", "[review]\nwhen = \"per_wave\"\n");
    assert_eq!(lines_of(&env)[0], "workflow mine");

    let legacy = Env::new();
    legacy.global_toml("preset = \"none\"\n");
    let (settings, sources) = legacy.load();
    let note = presets::legacy_note("none").expect("`none` has a legacy note");
    assert_eq!(sources.notes(), [note], "the loader keeps the note");
    let lines = show(&settings, &sources).lines;
    assert!(lines[0].starts_with("workflow "), "{lines:?}");
    assert_eq!(lines[1], note, "the note follows the preset line");
}

#[test]
fn show_lists_what_is_off() {
    let env = Env::new();
    env.global_toml("version = 2\n[review]\nindependent_model = false\n");
    let lines = lines_of(&env);
    let at = lines.iter().position(|l| l == "off:").unwrap_or_else(|| panic!("no `off:` line: {lines:?}"));
    let off = &lines[at + 1..];
    assert!(off.iter().any(|l| l.trim_start().starts_with("workflow.review.independent_model = false")), "{off:?}");
    assert!(off.iter().all(|l| !l.contains("workflow.gate.max_replans")), "a value that is not off is not listed: {off:?}");
}

#[test]
fn show_lists_stages() {
    let env = Env::new();
    env.global_toml("preset = \"mine\"\n");
    env.write_home("workflows/mine.toml", "[[stage]]\nid = \"e2e\"\nafter = \"check\"\nrun = \"npm run e2e\"\n");
    let lines = lines_of(&env);
    let stage = line_for(&lines, "stage e2e after check: run npm run e2e");
    assert!(stage.ends_with(']'), "the stage ends with the layer it came from: {stage}");
}

#[test]
fn keys_md_has_one_heading_per_table_and_the_help_lines() {
    let md = keys(Format::Md);
    for heading in ["### workflow.review", "### workflow.checks", "### hooks"] {
        assert_eq!(md.matches(&format!("{heading}\n")).count(), 1, "one `{heading}` heading");
    }
    assert!(!md.contains("### permissions"), "only workflow and hooks keys are listed");
    let key = Registry::shared()
        .all()
        .iter()
        .find(|k| k.path.starts_with("workflow.") && !k.why.is_empty())
        .expect("a workflow key with a why");
    assert!(md.contains(&key.why), "the why of {} is missing", key.path);
    if !key.example.is_empty() {
        assert!(md.contains(&key.example), "the example of {} is missing", key.path);
    }
}

#[test]
fn keys_md_is_deterministic() {
    let (first, second) = (keys(Format::Md), keys(Format::Md));
    assert!(!first.is_empty());
    assert_eq!(first, second);
    assert_eq!(keys(Format::Json), keys(Format::Json));
}

#[test]
fn keys_json_is_a_valid_schema() {
    let schema = json_keys();
    assert!(schema["$schema"].as_str().is_some_and(|s| s.contains("2020-12")), "{}", schema["$schema"]);
    assert_eq!(schema["title"], "teff workflow file");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);

    let when = &schema["properties"]["review"]["properties"]["when"];
    let choices: Vec<&str> = when["enum"].as_array().unwrap_or_else(|| panic!("review.when has no enum: {when}")).iter().filter_map(Value::as_str).collect();
    assert!(choices.contains(&"per_task") && choices.contains(&"off"), "{choices:?}");
    assert!(when["description"].as_str().is_some_and(|d| !d.is_empty()), "{when}");

    let replans = &schema["properties"]["gate"]["properties"]["max_replans"];
    assert_eq!(replans["type"], "integer", "{replans}");
    assert_eq!((replans["minimum"].as_i64(), replans["maximum"].as_i64()), (Some(0), Some(10)), "{replans}");
    assert_eq!(replans["default"].as_i64(), Some(2), "{replans}");
}

#[test]
fn keys_json_has_extends_and_stage_arrays() {
    let schema = json_keys();
    assert_eq!(schema["properties"]["extends"]["type"], "string");
    let stage = &schema["properties"]["stage"];
    assert_eq!((stage["type"].as_str(), stage["items"]["type"].as_str()), (Some("array"), Some("object")), "{stage}");
    let after = stage["items"]["properties"]["after"]["enum"].as_array().unwrap_or_else(|| panic!("no enum on stage.after: {stage}"));
    assert!(after.iter().any(|v| v == "plan") && after.iter().any(|v| v == "verify"), "{after:?}");
    let hooks = &schema["properties"]["hooks"];
    assert_eq!((hooks["type"].as_str(), hooks["items"]["type"].as_str()), (Some("array"), Some("object")), "{hooks}");
}

#[test]
fn a_new_registry_row_appears_in_both_formats() {
    let demo = Key {
        doc: "A demo flag",
        help: "demo help text".into(),
        why: "demo why text".into(),
        example: "zzdemo.flag = true".into(),
        ..row("workflow.zzdemo.flag", ValueKind::Bool, Strict::None)
    };
    let mut rows = Registry::shared().all().to_vec();
    rows.push(demo);
    let registry = Registry::from_keys(rows);

    let md = keys_of(&registry, Format::Md);
    assert!(md.contains("### workflow.zzdemo"), "{md}");
    for text in ["demo help text", "demo why text", "zzdemo.flag = true"] {
        assert!(md.contains(text), "{text} missing from the Markdown");
    }

    let schema: Value = serde_json::from_str(&keys_of(&registry, Format::Json)).expect("valid JSON");
    let flag = &schema["properties"]["zzdemo"]["properties"]["flag"];
    assert_eq!(flag["type"], "boolean", "{flag}");
    assert_eq!(flag["description"], "A demo flag", "{flag}");
}
