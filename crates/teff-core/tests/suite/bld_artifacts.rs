use std::fs;
use std::path::Path;

use teff_core::config::WavesCfg;
use teff_core::workflow::artifacts::hooks;
use teff_core::workflow::waves::{CheckOutcome, Wave};
use teff_gate::plan::{DecisionDraft, Plan, TaskPlan};

fn config() -> WavesCfg {
    WavesCfg {
        specs: "write".into(),
        ..WavesCfg::default()
    }
}

fn plan() -> Plan {
    Plan {
        understanding: "Ship widgets".into(),
        tasks: vec![
            TaskPlan {
                id: "build".into(),
                title: "Build widgets".into(),
                steps: vec!["Implement widgets".into()],
                requirements: vec!["Widgets work".into()],
                files: vec!["src/input.rs".into()],
                write_set: vec!["src/widget.rs".into()],
                verification: vec!["check widgets".into(), "lint widgets".into()],
                commands: vec!["format widgets".into()],
                ..TaskPlan::default()
            },
            TaskPlan {
                id: "docs".into(),
                title: "Document widgets".into(),
                after: vec!["build".into()],
                requirements: vec!["Documented".into()],
                verification: vec!["check widgets".into()],
                write_set: vec!["docs/widgets.md".into()],
                ..TaskPlan::default()
            },
        ],
        decisions: vec![DecisionDraft {
            title: "Store widgets".into(),
            context: "Widgets need storage".into(),
            decision: "Use files".into(),
            consequences: "Files need backups".into(),
        }],
    }
}

fn wave(id: &str, tasks: &[&str]) -> Wave {
    Wave {
        id: id.into(),
        tasks: tasks.iter().map(|task| (*task).into()).collect(),
        ..Wave::default()
    }
}

fn check(task: Option<&str>, command: &str, passed: bool) -> CheckOutcome {
    CheckOutcome {
        task: task.map(str::to_owned),
        command: command.into(),
        passed,
    }
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

#[test]
fn writes_numbered_phase_and_units_from_every_plan_field() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".bld")).unwrap();
    fs::create_dir(root.path().join(".bld/04-old")).unwrap();
    let hooks = hooks(root.path(), &config()).unwrap();
    hooks.on_start(&plan(), &wave("W1", &["build"]));
    let phase = ".bld/05-ship-widgets";
    let phase_text = read(root.path(), &format!("{phase}/PHASE.md"));
    for expected in [
        "Ship widgets",
        "W1",
        "src/widget.rs",
        "docs/widgets.md",
        "build",
    ] {
        assert!(phase_text.contains(expected), "{expected}");
    }
    for unit in ["01-build-widgets", "02-document-widgets"] {
        for file in ["spec", "pointers", "dod", "e2e"] {
            assert!(
                root.path()
                    .join(format!("{phase}/{unit}/{file}.md"))
                    .is_file()
            );
        }
    }
    let unit = format!("{phase}/01-build-widgets");
    let spec = read(root.path(), &format!("{unit}/spec.md"));
    assert!(spec.contains("1. Implement widgets"));
    assert!(spec.contains("Widgets work"));
    assert!(
        read(root.path(), &format!("{phase}/02-document-widgets/spec.md")).contains("After: build")
    );
    let pointers = read(root.path(), &format!("{unit}/pointers.md"));
    assert!(pointers.contains("src/input.rs"));
    assert!(pointers.contains("src/widget.rs"));
    let dod = read(root.path(), &format!("{unit}/dod.md"));
    assert_eq!(dod.matches("- [ ]").count(), 3);
    for expected in ["check widgets", "lint widgets", "format widgets", "exit 0"] {
        assert!(read(root.path(), &format!("{unit}/e2e.md")).contains(expected));
    }
}

#[test]
fn project_templates_render_task_fields_and_s2_formatters() {
    let root = tempfile::tempdir().unwrap();
    let templates = root.path().join(".teff/templates/bld");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("spec.md"), "${project.name} ${phase.id} ${unit.id} ${task.id}: ${task.title}\n${task.steps|lines}\n${task.files|csv}\n${task.write_set|first}\n${task.after|csv}\n").unwrap();
    let hooks = hooks(root.path(), &config()).unwrap();
    hooks.on_start(&plan(), &wave("W1", &["build"]));
    let spec = read(root.path(), ".bld/01-ship-widgets/01-build-widgets/spec.md");
    assert!(spec.contains("01-ship-widgets 01-build-widgets build: Build widgets"));
    assert!(spec.contains("Implement widgets\nsrc/input.rs\nsrc/widget.rs"));
    assert!(!spec.contains("${"));
    assert!(
        read(
            root.path(),
            ".bld/01-ship-widgets/02-document-widgets/spec.md"
        )
        .ends_with("build\n")
    );
}

#[test]
fn passed_checks_tick_only_matching_boxes_and_update_one_status_row() {
    let root = tempfile::tempdir().unwrap();
    let hooks = hooks(root.path(), &config()).unwrap();
    let wave = wave("W1", &["build"]);
    hooks.on_start(&plan(), &wave);
    let dod = ".bld/01-ship-widgets/01-build-widgets/dod.md";
    hooks.on_gate(
        &plan(),
        &wave,
        &[
            check(Some("build"), "check widgets", true),
            check(Some("build"), "lint widgets", false),
        ],
    );
    let text = read(root.path(), dod);
    assert!(text.contains("- [x] `check widgets`"));
    assert!(text.contains("- [ ] `lint widgets`"));
    assert!(text.contains("- [ ] Widgets work"));
    assert!(read(root.path(), ".bld/README.md").contains("| failed |"));
    hooks.on_gate(
        &plan(),
        &wave,
        &[check(Some("build"), "lint widgets", true)],
    );
    let text = read(root.path(), dod);
    assert_eq!(text.matches("- [x]").count(), 3);
    let readme = read(root.path(), ".bld/README.md");
    assert_eq!(
        readme
            .matches("| `01-ship-widgets/01-build-widgets` |")
            .count(),
        1
    );
    assert!(readme.contains("| done |"));
    assert!(!readme.contains("| failed |"));
    assert!(
        !read(
            root.path(),
            ".bld/01-ship-widgets/02-document-widgets/dod.md"
        )
        .contains("[x]")
    );
    hooks.on_gate(
        &plan(),
        &wave,
        &[check(Some("build"), "check widgets", false)],
    );
    assert!(read(root.path(), dod).contains("- [ ] `check widgets`"));
    assert!(read(root.path(), dod).contains("- [ ] Widgets work"));
}

#[test]
fn wave_checks_apply_only_to_tasks_in_that_wave() {
    let root = tempfile::tempdir().unwrap();
    let hooks = hooks(root.path(), &config()).unwrap();
    let wave = wave("W1", &["build"]);
    hooks.on_start(&plan(), &wave);
    hooks.on_gate(
        &plan(),
        &wave,
        &[
            check(None, "check widgets", true),
            check(None, "lint widgets", true),
        ],
    );
    assert!(
        read(root.path(), ".bld/01-ship-widgets/01-build-widgets/dod.md")
            .contains("[x] Widgets work")
    );
    assert!(
        !read(
            root.path(),
            ".bld/01-ship-widgets/02-document-widgets/dod.md"
        )
        .contains("[x]")
    );
}

#[test]
fn later_waves_preserve_ticks_and_do_not_duplicate_phases_or_adrs() {
    let root = tempfile::tempdir().unwrap();
    let hooks = hooks(root.path(), &config()).unwrap();
    let first = wave("W1", &["build"]);
    hooks.on_start(&plan(), &first);
    hooks.on_gate(&plan(), &first, &[check(None, "check widgets", true)]);
    hooks.on_start(&plan(), &wave("W2", &["docs"]));
    hooks.on_start(&plan(), &wave("W2", &["docs"]));
    assert!(
        read(root.path(), ".bld/01-ship-widgets/01-build-widgets/dod.md")
            .contains("[x] `check widgets`")
    );
    let phase = read(root.path(), ".bld/01-ship-widgets/PHASE.md");
    assert!(phase.contains("W1"));
    assert_eq!(phase.matches("| W2 |").count(), 1);
    assert_eq!(
        fs::read_dir(root.path().join("docs/decisions"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(fs::read_dir(root.path().join(".bld")).unwrap().count(), 2);
}

#[test]
fn adr_numbering_continues_highest_and_uses_proposed_layout() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("docs/decisions")).unwrap();
    fs::write(
        root.path().join("docs/decisions/0042-existing.md"),
        "existing",
    )
    .unwrap();
    fs::write(root.path().join("docs/decisions/0002-old.md"), "old").unwrap();
    let mut plan = plan();
    plan.decisions.push(DecisionDraft {
        title: "Back up files".into(),
        ..DecisionDraft::default()
    });
    hooks(root.path(), &config())
        .unwrap()
        .on_start(&plan, &wave("W1", &["build"]));
    let adr = read(root.path(), "docs/decisions/0043-store-widgets.md");
    for expected in [
        "ADR 0043",
        "Status: proposed",
        "## Context",
        "Widgets need storage",
        "## Decision",
        "Use files",
        "## Consequences",
        "Files need backups",
    ] {
        assert!(adr.contains(expected), "{expected}");
    }
    assert!(
        root.path()
            .join("docs/decisions/0044-back-up-files.md")
            .is_file()
    );
    assert_eq!(
        read(root.path(), "docs/decisions/0042-existing.md"),
        "existing"
    );
}

#[test]
fn adr_template_is_overridable() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join(".teff/templates/bld")).unwrap();
    fs::write(
        root.path().join(".teff/templates/bld/adr.md"),
        "Status: proposed\n${cfg.adr.number}: ${cfg.adr.title}\n${cfg.adr.decision}",
    )
    .unwrap();
    hooks(root.path(), &config())
        .unwrap()
        .on_start(&plan(), &wave("W1", &["build"]));
    assert_eq!(
        read(root.path(), "docs/decisions/0001-store-widgets.md"),
        "Status: proposed\n0001: Store widgets\nUse files"
    );
}

#[test]
fn specs_off_returns_no_hooks_and_writes_nothing() {
    let root = tempfile::tempdir().unwrap();
    assert!(hooks(root.path(), &WavesCfg::default()).is_none());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn configured_directories_are_used() {
    let root = tempfile::tempdir().unwrap();
    let cfg = WavesCfg {
        specs_dir: "plans".into(),
        adr_dir: "decisions".into(),
        ..config()
    };
    hooks(root.path(), &cfg)
        .unwrap()
        .on_start(&plan(), &wave("W1", &["build"]));
    assert!(root.path().join("plans/01-ship-widgets/PHASE.md").is_file());
    assert!(root.path().join("plans/README.md").is_file());
    assert!(
        root.path()
            .join("decisions/0001-store-widgets.md")
            .is_file()
    );
    assert!(!root.path().join(".bld").exists());
}

#[test]
fn output_paths_cannot_escape_the_project() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("project");
    fs::create_dir(&root).unwrap();
    for cfg in [
        WavesCfg {
            specs_dir: "../escaped".into(),
            ..config()
        },
        WavesCfg {
            adr_dir: "../escaped".into(),
            ..config()
        },
        WavesCfg {
            specs_dir: outer.path().join("escaped").display().to_string(),
            ..config()
        },
    ] {
        hooks(&root, &cfg)
            .unwrap()
            .on_start(&plan(), &wave("W1", &["build"]));
    }
    assert!(!outer.path().join("escaped").exists());
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn output_symlinks_cannot_escape_the_project() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join(".bld")).unwrap();
    hooks(root.path(), &config())
        .unwrap()
        .on_start(&plan(), &wave("W1", &["build"]));
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}
