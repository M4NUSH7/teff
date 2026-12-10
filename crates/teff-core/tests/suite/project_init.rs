//! `project_init`: the file set of `teff init-teff`, planned, applied and never overwritten.

use crate::config_common;

use std::fs;

use config_common::Env;
use serde_json::Value;
use teff_core::config::{self, Git};
use teff_core::project_init::{FileAction, FileKind, InitPlan, apply, plan};
use teff_core::sot::SotState;

fn planned(env: &Env) -> InitPlan {
    let (machine, _) = env.load();
    plan(env.root(), &env.project.name, &machine)
}

fn cargo_project() -> Env {
    let env = Env::new();
    env.write_project("Cargo.toml", "[package]\nname = \"demo\"\n");
    env
}

fn read(env: &Env, rel: &str) -> String {
    fs::read_to_string(env.root().join(rel)).unwrap()
}

#[test]
fn fresh_project_gets_scaffold_and_valid_workflow_json() {
    let env = cargo_project();
    let p = planned(&env);
    let kinds: Vec<FileKind> = p.files.iter().map(|f| f.kind).collect();
    assert_eq!(
        kinds,
        [
            FileKind::TeffMd,
            FileKind::WorkflowJson,
            FileKind::ConfigToml,
            FileKind::SotToml,
            FileKind::BldReadme,
            FileKind::BldTemplate,
            FileKind::BldTemplate,
            FileKind::BldTemplate,
            FileKind::BldTemplate,
            FileKind::BldTemplate,
            FileKind::BldTemplate,
            FileKind::BldTemplate
        ]
    );
    assert!(p.files.iter().all(|f| matches!(f.action, FileAction::Create { .. })));

    let report = apply(&p).unwrap();
    assert_eq!((report.wrote, report.kept), (12, 0));
    assert!(read(&env, ".bld/README.md").contains("| Unit |"));
    for name in ["phase", "spec", "pointers", "dod", "e2e", "adr", "readme"] {
        assert!(!read(&env, &format!(".teff/templates/bld/{name}.md")).is_empty());
    }

    let doc: Value = serde_json::from_str(&read(&env, ".teff/workflow.json")).unwrap();
    for (key, value) in doc.as_object().unwrap() {
        config::rules::check(&format!("workflow.{key}"), value).unwrap();
    }
    assert_eq!(doc["checks"]["typecheck"], "cargo check");
    let defaults = serde_json::to_value(Git::default()).unwrap();
    assert_eq!(doc["git"]["push_kinds"], defaults["push_kinds"]);
    assert_eq!(doc["git"]["prune"], defaults["prune"]);
    assert_eq!(doc["git"]["protect_default"], defaults["protect_default"]);
    let push = &doc["git"]["push_kinds"];
    assert_eq!(push["main"], true);
    assert_eq!(push["tags"], true);
    for kind in ["unit", "base", "integ"] {
        assert_eq!(push[kind], false, "{kind}");
    }
}

#[test]
fn config_toml_copies_the_machine_mode_and_deny_list() {
    let env = cargo_project();
    let machine =
        config::load_with_sources(&env.home, &env.project, &env.library, env.root()).unwrap().0;
    apply(&plan(env.root(), &env.project.name, &machine)).unwrap();
    let text = read(&env, ".teff/config.toml");
    assert!(!text.contains("yolo"));
    let table: toml::Table = toml::from_str(&text).unwrap();
    let permissions = table["permissions"].as_table().unwrap();
    assert_eq!(permissions["mode"].as_str(), Some("manual"));
    let deny: Vec<&str> =
        permissions["deny"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(deny, machine.config.permissions.deny);
    assert!(!deny.is_empty());

    let auto = cargo_project();
    auto.write_home("config.toml", "[permissions]\nmode = \"auto\"\n");
    apply(&planned(&auto)).unwrap();
    let table: toml::Table = toml::from_str(&read(&auto, ".teff/config.toml")).unwrap();
    assert_eq!(table["permissions"]["mode"].as_str(), Some("auto"));
}

#[test]
fn sot_toml_loads_without_warning_or_keywords() {
    let env = cargo_project();
    apply(&planned(&env)).unwrap();
    let sot = SotState::load(env.root().to_path_buf(), None);
    assert_eq!(sot.warning(), None);
    assert!(sot.snapshot().all().is_empty());
    assert!(read(&env, ".teff/sot.toml").contains("/sot init"));
}

#[test]
fn second_apply_writes_nothing() {
    let env = cargo_project();
    apply(&planned(&env)).unwrap();
    fs::write(env.root().join("TEFF.md"), "my own words\n").unwrap();
    fs::write(env.root().join(".teff/templates/bld/spec.md"), "custom template\n").unwrap();
    let rels: Vec<&str> = planned(&env).files.iter().map(|file| file.rel).collect();
    let before: Vec<String> = rels.iter().map(|r| read(&env, r)).collect();

    let report = apply(&planned(&env)).unwrap();
    assert_eq!((report.wrote, report.kept), (0, 12));
    assert_eq!(report.lines.len(), 12);
    assert!(report.lines.iter().all(|l| l.starts_with("kept ") && l.ends_with("(it exists)")));
    let after: Vec<String> = rels.iter().map(|r| read(&env, r)).collect();
    assert_eq!(before, after);
    assert_eq!(after[0], "my own words\n");
}

#[test]
fn a_file_that_appears_after_plan_is_not_overwritten() {
    let env = cargo_project();
    let p = planned(&env);
    fs::write(env.root().join("TEFF.md"), "arrived later\n").unwrap();
    let report = apply(&p).unwrap();
    assert_eq!((report.wrote, report.kept), (11, 1));
    assert_eq!(report.lines[0], "kept TEFF.md (it exists)");
    assert_eq!(read(&env, "TEFF.md"), "arrived later\n");
}

#[test]
fn written_files_restate_the_machine_defaults() {
    let env = cargo_project();
    let (before, _) = env.load();
    apply(&plan(env.root(), &env.project.name, &before)).unwrap();
    env.approve();
    let (after, _) = env.load();
    assert_eq!(after.config.permissions, before.config.permissions);
    assert_eq!(after.workflow.git, before.workflow.git);
    assert!(after.warnings.is_empty(), "{:?}", after.warnings);
}
