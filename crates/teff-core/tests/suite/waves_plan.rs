//! 22/01: waves from the plan: layers by `after`, overlap, the size rules and the refusal of bad `after` ids.

use serde_json::json;
use teff_core::config::WavesCfg;
use teff_core::plan_gate::TasksExt;
use teff_core::workflow::waves::view::{WaveBoard, WaveState};
use teff_core::workflow::waves::{Wave, WaveError, plan_waves, qualifies};
use teff_core::workflow::{Tasks, parse_tasks};
use teff_gate::plan::{Plan, TaskPlan};

fn task(id: &str, after: &[&str], write: &[&str]) -> TaskPlan {
    TaskPlan {
        id: id.into(),
        title: format!("task {id}"),
        steps: vec!["do it".into()],
        write_set: write.iter().map(|s| s.to_string()).collect(),
        verification: vec!["check".into()],
        after: after.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn plan(tasks: Vec<TaskPlan>) -> Plan {
    Plan { understanding: "change things".into(), tasks, ..Default::default() }
}

/// Waves that accept any size, so a test sees only the layering.
fn open_cfg() -> WavesCfg {
    WavesCfg { enabled: true, min_units: 1, ..Default::default() }
}

fn ids(waves: &teff_core::workflow::waves::WavePlan) -> Vec<Vec<&str>> {
    waves.waves.iter().map(|w| w.tasks.iter().map(String::as_str).collect()).collect()
}

#[test]
fn tasks_are_layered_by_after() {
    let p = plan(vec![
        task("T1", &[], &["a.rs"]),
        task("T2", &[], &["b.rs"]),
        task("T3", &["T1"], &["c.rs"]),
        task("T4", &["T2", "T3"], &["d.rs"]),
    ]);
    let waves = plan_waves(&p, &open_cfg()).unwrap();
    assert_eq!(ids(&waves), [vec!["T1", "T2"], vec!["T3"], vec!["T4"]]);
    let named: Vec<&str> = waves.waves.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(named, ["W1", "W2", "W3"]);
    assert!(waves.waves.iter().all(|w| w.base_sha.is_empty()));
}

#[test]
fn tasks_with_overlapping_write_sets_move_to_a_later_wave() {
    let p = plan(vec![
        task("T1", &[], &["src/a.rs"]),
        task("T2", &[], &["src/"]),
        task("T3", &[], &["docs/x.md"]),
        task("T4", &[], &["src/a.rs"]),
    ]);
    let waves = plan_waves(&p, &open_cfg()).unwrap();
    // T2 holds the folder T1 writes in, and T4 writes T1's file: both wait, and they overlap each other.
    assert_eq!(ids(&waves), [vec!["T1", "T3"], vec!["T2"], vec!["T4"]]);
}

#[test]
fn a_wave_above_max_units_splits_into_even_chunks() {
    let tasks: Vec<TaskPlan> = (1..=9).map(|n| task(&format!("T{n}"), &[], &[&format!("f{n}.rs")])).collect();
    let nine = plan(tasks);
    let split = plan_waves(&nine, &WavesCfg { max_units: 8, ..open_cfg() }).unwrap();
    assert_eq!(split.waves.iter().map(|w| w.tasks.len()).collect::<Vec<_>>(), [5, 4]);
    let thirds = plan_waves(&nine, &WavesCfg { max_units: 4, ..open_cfg() }).unwrap();
    assert_eq!(thirds.waves.iter().map(|w| w.tasks.len()).collect::<Vec<_>>(), [3, 3, 3]);
    let every: Vec<&str> = thirds.waves.iter().flat_map(|w| w.tasks.iter().map(String::as_str)).collect();
    assert_eq!(every, ["T1", "T2", "T3", "T4", "T5", "T6", "T7", "T8", "T9"]);
}

#[test]
fn a_small_wave_is_a_finding_under_warn_and_a_refusal_under_block() {
    let p = plan(vec![task("T1", &[], &["a.rs"]), task("T2", &["T1"], &["b.rs"]), task("T3", &["T2"], &["c.rs"]), task("T4", &["T3"], &["d.rs"])]);
    let warn = plan_waves(&p, &WavesCfg { enabled: true, min_units: 3, enforce: "warn".into(), ..Default::default() }).unwrap();
    assert_eq!(warn.waves.len(), 4);
    assert_eq!(warn.findings.len(), 4);
    assert!(warn.findings[0].contains("wave W1 holds 1"), "{:?}", warn.findings);
    let off = plan_waves(&p, &WavesCfg { enabled: true, min_units: 3, enforce: "off".into(), ..Default::default() }).unwrap();
    assert!(off.findings.is_empty());
    let block = plan_waves(&p, &WavesCfg { enabled: true, min_units: 3, enforce: "block".into(), ..Default::default() });
    match block {
        Err(WaveError::Refused(why)) => assert!(why.contains("wave W1"), "{why}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_full_wave_raises_no_finding() {
    let p = plan(vec![task("T1", &[], &["a.rs"]), task("T2", &[], &["b.rs"]), task("T3", &[], &["c.rs"])]);
    let waves = plan_waves(&p, &WavesCfg { enabled: true, ..Default::default() }).unwrap();
    assert!(waves.findings.is_empty());
    assert_eq!(ids(&waves), [vec!["T1", "T2", "T3"]]);
}

#[test]
fn an_unknown_after_and_a_cycle_are_errors() {
    let unknown = plan(vec![task("T1", &[], &["a.rs"]), task("T2", &["T9"], &["b.rs"])]);
    assert_eq!(plan_waves(&unknown, &open_cfg()), Err(WaveError::UnknownAfter { task: "T2".into(), after: "T9".into() }));
    let cycle = plan(vec![task("T1", &["T2"], &["a.rs"]), task("T2", &["T1"], &["b.rs"])]);
    match plan_waves(&cycle, &open_cfg()) {
        Err(WaveError::Cycle(ring)) => {
            assert_eq!(ring.first(), ring.last());
            assert!(ring.contains(&"T1".to_string()) && ring.contains(&"T2".to_string()), "{ring:?}");
        }
        other => panic!("expected a cycle, got {other:?}"),
    }
    let own = plan(vec![task("T1", &["T1"], &["a.rs"])]);
    assert!(matches!(plan_waves(&own, &open_cfg()), Err(WaveError::Cycle(_))));
}

#[test]
fn a_plan_runs_in_waves_only_when_enabled_and_big_enough() {
    let four = plan((1..=4).map(|n| task(&format!("T{n}"), &[], &[&format!("f{n}.rs")])).collect());
    let three = plan((1..=3).map(|n| task(&format!("T{n}"), &[], &[&format!("f{n}.rs")])).collect());
    let on = WavesCfg { enabled: true, ..Default::default() };
    assert!(qualifies(&four, &on));
    assert!(!qualifies(&three, &on), "below min_tasks the plan runs task by task");
    assert!(!qualifies(&four, &WavesCfg::default()), "the built-in default is off");
}

#[test]
fn the_plan_tool_refuses_an_unknown_after_and_a_cycle_and_keeps_a_valid_one() {
    let task = |id: &str, after: &[&str]| json!({"id": id, "title": id, "steps": ["s"], "write_set": [format!("{id}.rs")], "verification": ["v"], "after": after});
    let ok = json!([task("T1", &[]), task("T2", &["T1"])]);
    assert_eq!(Tasks.validate(&ok), Ok(2));
    let parsed = parse_tasks(&ok).unwrap();
    assert_eq!(parsed[1].after, ["T1"]);
    let unknown = Tasks.validate(&json!([task("T1", &["T7"])])).unwrap_err();
    assert!(unknown.contains("unknown task T7"), "{unknown}");
    let cycle = Tasks.validate(&json!([task("T1", &["T2"]), task("T2", &["T1"])])).unwrap_err();
    assert!(cycle.contains("cycle"), "{cycle}");
    let schema = Tasks.schema();
    assert!(schema["items"]["properties"]["after"]["description"].as_str().unwrap().contains("no cycle"));
}

#[test]
fn the_wave_board_shows_each_wave_with_its_state() {
    let board = WaveBoard::default();
    assert_eq!(board.lines(&|_| Vec::new()), ["no wave plan in this session"]);
    let waves = [
        Wave { id: "W1".into(), tasks: vec!["T1".into(), "T2".into()], base_sha: String::new() },
        Wave { id: "W2".into(), tasks: vec!["T3".into()], base_sha: String::new() },
    ];
    board.set(&waves, &["wave W2 holds 1 of the 3 tasks a wave should hold at least".to_string()]);
    board.state("W1", WaveState::Shipped);
    board.done("W1", 2);
    board.state("W2", WaveState::Review);
    let lines = board.lines(&|task| if task == "T3" { vec!["W-A12F".to_string()] } else { Vec::new() });
    assert_eq!(lines[0], "2 waves");
    assert_eq!(lines[1], "W1 shipped 2/2: T1, T2");
    assert_eq!(lines[2], "W2 review 0/1: T3 (W-A12F)");
    assert!(lines[3].starts_with("finding: wave W2 holds 1"));
}
