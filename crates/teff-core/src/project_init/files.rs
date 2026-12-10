//! The text of each file `teff init-teff` writes.

use serde_json::{Map, Value, json};

use crate::config::{Checks, Git, PermissionMode};

/// The git keys init-teff writes, taken from `Git::default()` so they cannot drift from it.
const GIT_KEYS: [&str; 3] = ["push_kinds", "prune", "protect_default"];

/// The `TEFF.md` template: the project name and its detected checks.
pub fn teff_md(project: &str, checks: &Checks) -> String {
    let mut text = format!("# {project}\n\nInstructions for the agent working in this project. Keep them short.\n\n## Checks\n\n");
    let listed: Vec<(&str, &String)> = [
        ("typecheck", &checks.typecheck),
        ("test", &checks.test),
        ("lint", &checks.lint),
    ]
    .into_iter()
    .filter_map(|(name, cmd)| cmd.as_ref().map(|c| (name, c)))
    .collect();
    if listed.is_empty() {
        text.push_str("No checks detected. Add them to `.teff/workflow.json`.\n");
    } else {
        for (name, cmd) in listed {
            text.push_str(&format!("- {name}: `{cmd}`\n"));
        }
    }
    text
}

fn workflow_doc(checks: &Checks) -> Map<String, Value> {
    let mut found = Map::new();
    for (name, cmd) in [
        ("typecheck", &checks.typecheck),
        ("test", &checks.test),
        ("lint", &checks.lint),
    ] {
        if let Some(cmd) = cmd {
            found.insert(name.into(), Value::String(cmd.clone()));
        }
    }
    let mut doc = Map::new();
    doc.insert("version".into(), json!(1));
    doc.insert("checks".into(), Value::Object(found));
    doc
}

fn render(doc: Map<String, Value>) -> String {
    serde_json::to_string_pretty(&Value::Object(doc)).expect("JSON values serialise") + "\n"
}

/// `{"version": 1, "checks": {...}}` with the detected checks only.
pub fn workflow_json(checks: &Checks) -> String {
    render(workflow_doc(checks))
}

/// [`workflow_json`] plus the `git` block: push switches, prune policy and `protect_default`.
pub(super) fn workflow_json_with_git(checks: &Checks) -> String {
    let mut doc = workflow_doc(checks);
    let defaults = serde_json::to_value(Git::default()).expect("settings types serialise to JSON");
    let git: Map<String, Value> = GIT_KEYS
        .iter()
        .filter_map(|k| defaults.get(*k).map(|v| ((*k).to_string(), v.clone())))
        .collect();
    doc.insert("git".into(), Value::Object(git));
    render(doc)
}

/// `.teff/config.toml`: the machine's permission mode and deny list, verbatim and in order.
pub(super) fn config_toml(mode: PermissionMode, deny: &[String]) -> String {
    let mode = match mode {
        PermissionMode::Manual => "manual",
        PermissionMode::Auto => "auto",
    };
    let deny: Vec<String> = deny
        .iter()
        .map(|rule| Value::String(rule.clone()).to_string())
        .collect();
    format!(
        "# Project permission defaults. A change here asks for approval at the next start.\n[permissions]\nmode = \"{mode}\"\ndeny = [{}]\n",
        deny.join(", ")
    )
}

/// `.teff/sot.toml`: a pointer to `/sot init` and an empty settings table.
pub(super) fn sot_toml() -> String {
    "# Source-of-truth keywords for this project. Run /sot init to propose them.\n[settings]\n".into()
}

pub(super) fn bld_files() -> Vec<(super::FileKind, &'static str, String)> {
    use super::FileKind;
    use crate::workflow::artifacts::templates::BUILTINS;

    let paths = [
        ".teff/templates/bld/phase.md",
        ".teff/templates/bld/spec.md",
        ".teff/templates/bld/pointers.md",
        ".teff/templates/bld/dod.md",
        ".teff/templates/bld/e2e.md",
        ".teff/templates/bld/adr.md",
        ".teff/templates/bld/readme.md",
    ];
    let mut files = vec![(FileKind::BldReadme, ".bld/README.md", BUILTINS[6].1.into())];
    files.extend(
        paths
            .into_iter()
            .zip(BUILTINS)
            .map(|(path, (_, text))| (FileKind::BldTemplate, path, text.into())),
    );
    files
}
