//! The shipped presets are workflow files: names, default, the `none` alias, values kept, file format.

use std::fs;
use std::path::Path;

use teff_core::config::schema::Registry;
use teff_core::config::schema::presets::{self, DEFAULT_PRESET, Preset};
use teff_core::config::workflow_file::{self, FileOrigin};
use teff_core::config::{self, Library, TeffHome, migrate};

const NAMES: [&str; 5] = ["classic", "standard", "solo", "strict", "docs"];
const NONE_NOTE: &str = "preset `none` is now `classic`; change workflow.preset";

/// The (path, value) list of each shipped preset as it was before the files were converted, in path order.
const RECORDED: [(&str, &[(&str, &str)]); 5] = [
    ("classic", &[
        ("judge.mode", "\"auto\""),
        ("plan.enforce", "true"),
        ("workflow.checks.test_at_end", "\"affected\""),
        ("workflow.git.commit", "\"per_task\""),
        ("workflow.git.on_base", "[\"docs\", \"chore\"]"),
        ("workflow.git.protect_default", "false"),
        ("workflow.git.push", "\"ask\""),
        ("workflow.policy.default_enforce", "\"warn\""),
        ("workflow.review.diff_check", "\"warn\""),
        ("workflow.review.independent_model", "true"),
        ("workflow.review.when", "\"per_task\""),
    ]),
    ("standard", &[
        ("judge.mode", "\"auto\""),
        ("memory.archive.roots", "[\".memory/runs/**\", \".memory/handoff/**\"]"),
        ("memory.sources.markdown", "[\"TEFF.md\", \"docs/**/*.md\", \"docs/decisions/**/*.md\"]"),
        ("plan.enforce", "true"),
        ("workflow.checks.test_at_end", "\"affected\""),
        ("workflow.ci.enforce", "\"warn\""),
        ("workflow.ci.provider", "\"auto\""),
        ("workflow.ci.when", "\"per_wave\""),
        ("workflow.deviation.on_unapproved", "\"refuse\""),
        ("workflow.deviation.require_reason", "\"warn\""),
        ("workflow.deviation.stop_after", "3"),
        ("workflow.git.commit", "\"per_task\""),
        ("workflow.git.mode", "\"waves\""),
        ("workflow.git.on_base", "[\"docs\", \"chore\"]"),
        ("workflow.git.protect_default", "false"),
        ("workflow.git.push", "\"ask\""),
        ("workflow.git.ship", "\"merge-no-ff\""),
        ("workflow.policy.default_enforce", "\"warn\""),
        ("workflow.review.diff_check", "\"warn\""),
        ("workflow.review.independent_model", "true"),
        ("workflow.review.when", "\"per_wave\""),
        ("workflow.waves.enabled", "true"),
        ("workflow.waves.max_units", "8"),
        ("workflow.waves.min_tasks", "4"),
        ("workflow.waves.min_units", "3"),
        ("workflow.waves.specs", "\"write\""),
        ("workflow.waves.tests", "\"affected\""),
    ]),
    ("solo", &[
        ("judge.mode", "\"auto\""),
        ("plan.enforce", "true"),
        ("workflow.checks.test_at_end", "\"affected\""),
        ("workflow.deviation.on_unapproved", "\"refuse\""),
        ("workflow.deviation.require_reason", "\"warn\""),
        ("workflow.deviation.stop_after", "3"),
        ("workflow.git.commit", "\"per_task\""),
        ("workflow.git.on_base", "[\"docs\", \"chore\"]"),
        ("workflow.git.protect_default", "false"),
        ("workflow.git.push", "\"never\""),
        ("workflow.policy.default_enforce", "\"warn\""),
        ("workflow.review.diff_check", "\"warn\""),
        ("workflow.review.independent_model", "true"),
        ("workflow.review.when", "\"per_task\""),
    ]),
    ("strict", &[
        ("judge.mode", "\"off\""),
        ("plan.enforce", "true"),
        ("workflow.checks.test_at_end", "\"full\""),
        ("workflow.ci.enforce", "\"block\""),
        ("workflow.ci.provider", "\"auto\""),
        ("workflow.ci.when", "\"per_wave\""),
        ("workflow.deviation.on_unapproved", "\"kill\""),
        ("workflow.deviation.require_reason", "\"block\""),
        ("workflow.deviation.stop_after", "1"),
        ("workflow.git.commit", "\"per_task\""),
        ("workflow.git.mode", "\"waves\""),
        ("workflow.git.on_base", "[\"docs\", \"chore\"]"),
        ("workflow.git.protect_default", "true"),
        ("workflow.git.push", "\"ask\""),
        ("workflow.git.ship", "\"merge-no-ff\""),
        ("workflow.git.sign_commits", "true"),
        ("workflow.policy.default_enforce", "\"block\""),
        ("workflow.review.diff_check", "\"block\""),
        ("workflow.review.independent_model", "true"),
        ("workflow.review.when", "\"per_wave\""),
        ("workflow.waves.enabled", "true"),
        ("workflow.waves.specs", "\"write\""),
        ("workflow.waves.tests", "\"full\""),
    ]),
    ("docs", &[
        ("judge.mode", "\"auto\""),
        ("plan.enforce", "true"),
        ("workflow.checks.test_at_end", "\"off\""),
        ("workflow.git.commit", "\"per_task\""),
        ("workflow.git.on_base", "[\"docs\", \"chore\"]"),
        ("workflow.git.protect_default", "false"),
        ("workflow.git.push", "\"ask\""),
        ("workflow.policy.default_enforce", "\"warn\""),
        ("workflow.review.diff_check", "\"off\""),
        ("workflow.review.independent_model", "true"),
        ("workflow.review.when", "\"per_plan\""),
    ]),
];

fn recorded(name: &str) -> Vec<(String, toml::Value)> {
    let (_, list) = RECORDED.iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("no record of {name}"));
    let mut out: Vec<(String, toml::Value)> = list
        .iter()
        .map(|(path, snippet)| {
            let table: toml::Table = toml::from_str(&format!("v = {snippet}")).unwrap();
            ((*path).to_string(), table["v"].clone())
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn values_of(preset: &Preset) -> Vec<(String, toml::Value)> {
    let mut out: Vec<(String, toml::Value)> = preset.values().into_iter().map(|v| (v.path, v.value)).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn the_shipped_names_and_default() {
    assert_eq!(presets::names(), NAMES);
    assert_eq!(DEFAULT_PRESET, "classic");
}

#[test]
fn none_loads_classic_with_a_note() {
    let classic = presets::load("classic").expect("classic is a shipped preset");
    let none = presets::load("none").expect("none still loads");
    assert_eq!(none.values(), classic.values());
    assert_eq!(presets::legacy_note("none"), Some(NONE_NOTE));
    assert_eq!(presets::legacy_note("solo"), None);
    assert!(!presets::names().contains(&"none"));

    // A config that names `none` starts, on `classic`, and the load says so.
    let tmp = tempfile::tempdir().unwrap();
    let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
    fs::create_dir_all(&home_dir).unwrap();
    fs::create_dir_all(&project_dir).unwrap();
    fs::write(home_dir.join("workflow.toml"), "version = 2\npreset = \"none\"\n").unwrap();
    let home = TeffHome::at(&home_dir);
    let project = teff_store::project::discover(&project_dir).unwrap();
    let library = Library::open(&home).unwrap();
    let (_, sources) = config::load_with_sources(&home, &project, &library, &project.root).expect("a config that says none loads");
    assert!(sources.notes().iter().any(|n| n.as_str() == NONE_NOTE), "{:?}", sources.notes());
}

#[test]
fn config_migrate_writes_the_default_preset_name() {
    let converted = migrate::convert(Path::new("workflow.json"), "{}").unwrap();
    assert!(converted.toml.contains("preset = \"classic\""), "{}", converted.toml);
}

#[test]
fn values_are_unchanged_by_the_conversion() {
    for name in NAMES {
        let preset = presets::load(name).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(values_of(&preset), recorded(name), "{name}");
    }
}

#[test]
fn every_shipped_file_passes_the_file_parser() {
    for name in NAMES {
        let text = presets::text(name).unwrap_or_else(|| panic!("no shipped text for {name}"));
        let path = format!("presets/{name}.toml");
        if let Err(problems) = workflow_file::parse(name, FileOrigin::Shipped, Path::new(&path), text) {
            panic!("{name}: {}", problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"));
        }
    }
}

#[test]
fn every_shipped_preset_validates_against_the_registry() {
    for name in NAMES {
        let preset = presets::load(name).unwrap_or_else(|e| panic!("{name}: {e}"));
        let problems = preset.validate(Registry::shared());
        assert!(problems.is_empty(), "{name}: {problems:?}");
    }
}

#[test]
fn no_shipped_file_uses_the_wrapper() {
    for name in NAMES {
        let text = presets::text(name).unwrap_or_else(|| panic!("no shipped text for {name}"));
        assert!(!text.contains("[workflow.") && !text.contains("[workflow]"), "{name} still has the wrapper");
    }
}

#[test]
fn text_is_byte_for_byte_the_file() {
    let text = presets::text("classic").expect("classic is a shipped preset");
    assert_eq!(text.lines().next(), Some("# classic: self-sizing; the default."));
    for name in NAMES {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/config/presets").join(format!("{name}.toml"));
        let on_disk = fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        assert_eq!(presets::text(name), Some(on_disk.as_str()), "{name}");
    }
}

#[test]
fn a_workflow_new_copy_extends_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = (tmp.path().join("home"), tmp.path().join("project"));
    let folder = project.join(".teff").join("workflows");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("mine.toml"), "extends = \"standard\"\n\n[review]\nwhen = \"per_task\"\n").unwrap();
    let chain = workflow_file::chain("mine", &home, &project).unwrap_or_else(|p| panic!("{p:?}"));
    assert_eq!(chain.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["standard", "mine"]);
    let mut want = recorded("standard");
    let at = want.iter().position(|(path, _)| path == "workflow.review.when").expect("standard sets review.when");
    want[at].1 = toml::Value::String("per_task".into());
    assert_eq!(values_of(&workflow_file::merged(&chain)), want);
}
