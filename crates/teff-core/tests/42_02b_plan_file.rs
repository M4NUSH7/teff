//! The plan file: milestones in order, rendered from a plan, parsed back, ticked in place.

use teff_core::kernel::plan_file::{from_plan, parse, read, render, tick, write};
use teff_core::kernel::types::Milestone;
use teff_gate::plan::{Plan, TaskPlan};

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn milestone(id: &str, write_set: &[&str], commands: &[&str]) -> Milestone {
    Milestone {
        id: id.into(),
        title: format!("Title of {id}"),
        goal: format!("Goal of {id}"),
        write_set: strings(write_set),
        commands: strings(commands),
        done: false,
    }
}

fn three() -> Vec<Milestone> {
    let mut done = milestone("m3", &["src/c.rs"], &["cargo test, all", "cargo clippy", "cargo fmt --check"]);
    done.done = true;
    vec![milestone("m1", &[], &["cargo check"]), milestone("m2", &["src/a.rs", "src/b.rs"], &["cargo test"]), done]
}

#[test]
fn from_plan_orders_commands_and_dedups() {
    let task = TaskPlan {
        id: "T1".into(),
        title: "Add the thing".into(),
        steps: strings(&["first step", "second step"]),
        write_set: strings(&["src/x.rs"]),
        commands: strings(&["a", "b"]),
        verification: strings(&["b", "c"]),
        ..TaskPlan::default()
    };
    let bare = TaskPlan { id: "T2".into(), title: "No steps".into(), ..TaskPlan::default() };
    let plan = Plan { tasks: vec![task, bare], ..Plan::default() };
    let milestones = from_plan(&plan);
    assert_eq!(milestones.len(), 2);
    let first = &milestones[0];
    assert_eq!((first.id.as_str(), first.title.as_str(), first.goal.as_str()), ("T1", "Add the thing", "first step"));
    assert_eq!(first.write_set, ["src/x.rs"]);
    assert_eq!(first.commands, ["a", "b", "c"]);
    assert!(!first.done);
    assert_eq!(milestones[1].goal, "No steps");
}

#[test]
fn render_then_parse_round_trips() {
    let milestones = three();
    let text = render(&milestones);
    assert!(text.starts_with("# Plan"), "{text}");
    assert_eq!(parse(&text).unwrap(), milestones);
}

#[test]
fn parse_rejects_milestone_without_id() {
    let err = parse("# Plan\n- [ ]\n").unwrap_err();
    assert!(err.contains('2'), "{err}");
}

#[test]
fn parse_rejects_duplicate_ids() {
    let text = render(&[milestone("m1", &[], &[]), milestone("m1", &[], &[])]);
    assert!(parse(&text).is_err());
}

#[test]
fn tick_changes_only_its_line() {
    let text = render(&three());
    let ticked = tick(&text, "m2").unwrap();
    assert_eq!(ticked.len(), text.len());
    let changed = text.bytes().zip(ticked.bytes()).filter(|(a, b)| a != b).count();
    assert_eq!(changed, 1);
    let parsed = parse(&ticked).unwrap();
    assert!(parsed[1].done && !parsed[0].done);
}

#[test]
fn tick_unknown_id_is_error() {
    let text = render(&three());
    assert_eq!(tick(&text, "m9"), Err("no milestone m9".to_string()));
}

#[test]
fn tick_is_idempotent() {
    let text = render(&three());
    let once = tick(&text, "m1").unwrap();
    assert_eq!(tick(&once, "m1").unwrap(), once);
}

#[test]
fn write_creates_folder_and_read_returns_same() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let milestones = three();
    let path = write(&root, "s1", &milestones).unwrap();
    assert_eq!(path, root.join(".teff").join("plans").join("s1.md"));
    assert!(path.is_file());
    assert_eq!(read(&path).unwrap(), milestones);
    dir.close().unwrap();
    assert!(!root.exists());
}
