//! Hook events: thirteen kinds, agent hooks on boundary events only, one `hooks.*` key set.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::path::Path;
use std::time::Duration;

use config_common::Env;
use serde_json::json;
use teff_core::config::rules::{self, ValueKind};
use teff_core::config::schema::Registry;
use teff_core::config::{self, HookEvent as CfgEvent};
use teff_core::hookrun::HookRunner;
use teff_core::hooks::{Hook, HookEvent, HookKind};
use teff_core::protocol::SessionId;

const NAMES: [&str; 13] = [
    "session_start", "user_prompt", "pre_tool", "post_tool", "gate_result", "subagent_start", "subagent_stop", "pre_git",
    "pre_compact", "turn_end", "session_end", "checkpoint", "memory_write",
];
const BOUNDARY: [CfgEvent; 5] = [CfgEvent::TurnEnd, CfgEvent::Checkpoint, CfgEvent::PreCompact, CfgEvent::SessionEnd, CfgEvent::SubagentStop];
const OTHERS: [CfgEvent; 8] = [
    CfgEvent::SessionStart, CfgEvent::UserPrompt, CfgEvent::PreTool, CfgEvent::PostTool, CfgEvent::GateResult, CfgEvent::SubagentStart,
    CfgEvent::PreGit, CfgEvent::MemoryWrite,
];
const NEEDS_ONE: &str = "needs exactly one of run or agent";
const NEVER_BLOCKS: &str = "an agent hook never blocks; fail_closed does not apply";

fn hook(event: CfgEvent, run: &str, agent: Option<&str>, fail_closed: bool) -> config::Hook {
    config::Hook { event, matcher: None, run: run.to_string(), timeout_ms: 20_000, fail_closed, agent: agent.map(String::from) }
}

fn session(name: &str) -> SessionId {
    SessionId(format!("hook-events-{name}"))
}

/// A script that writes `marker` when it starts.
fn marker_script(dir: &Path, marker: &Path) -> String {
    let (ext, body) = if cfg!(windows) {
        ("ps1", format!("Set-Content -Path '{}' -Value 'x'\nexit 0\n", marker.display()))
    } else {
        ("sh", format!("#!/bin/sh\nprintf x > '{}'\nexit 0\n", marker.display()))
    };
    let path = dir.join(format!("start.{ext}"));
    std::fs::write(&path, body).unwrap();
    path.to_string_lossy().into_owned()
}

fn turn_end(name: &str) -> HookEvent {
    HookEvent::TurnEnd { session: session(name), turn: 1 }
}

#[test]
fn the_event_names_are_thirteen_and_in_order() {
    let key = Registry::shared().get("hooks.event").expect("the hooks.event row");
    let ValueKind::Choice(listed) = key.kind.0 else { panic!("hooks.event is not a choice") };
    assert_eq!(listed, NAMES);
    for name in NAMES {
        assert!(rules::check("hooks.event", &json!(name)).is_ok(), "{name}");
    }
    assert!(rules::check("hooks.event", &json!("memory_read")).is_err());
}

#[test]
fn all_lists_thirteen_kinds_each_with_a_one_line_doc() {
    assert_eq!(HookKind::ALL.len(), 13);
    let names: Vec<&str> = HookKind::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(names, NAMES);
    for kind in HookKind::ALL {
        let doc = kind.doc();
        assert!(!doc.trim().is_empty(), "{} has no doc", kind.as_str());
        assert!(!doc.contains('\n'), "{} doc is not one line", kind.as_str());
    }
    assert!(HookKind::Checkpoint.doc().contains("milestone"), "{}", HookKind::Checkpoint.doc());
}

#[test]
fn new_events_have_kinds_and_sessions() {
    let checkpoint = HookEvent::Checkpoint { session: session("c"), milestone: 2, commit: Some("abc123".into()) };
    assert_eq!(checkpoint.kind().as_str(), "checkpoint");
    assert_eq!(checkpoint.session().0, "hook-events-c");
    let written = HookEvent::MemoryWrite { session: session("m"), id: "mem-1".into(), kind: "decision".into() };
    assert_eq!(written.kind().as_str(), "memory_write");
    assert_eq!(written.session().0, "hook-events-m");
    let boundary: Vec<&str> = HookKind::ALL.iter().filter(|k| k.is_boundary()).map(|k| k.as_str()).collect();
    assert_eq!(boundary, ["subagent_stop", "pre_compact", "turn_end", "session_end", "checkpoint"]);
}

#[test]
fn an_agent_hook_on_a_boundary_event_is_valid() {
    for event in BOUNDARY {
        assert_eq!(hook(event, "", Some("scribe"), false).problem(), None, "{}", event.as_str());
    }
    assert_eq!(hook(CfgEvent::PreTool, "echo hi", None, true).problem(), None);
}

#[test]
fn an_agent_hook_on_pre_tool_is_refused_with_the_exact_text() {
    for event in OTHERS {
        let expected = format!(
            "an agent hook is allowed only on turn_end, checkpoint, pre_compact, session_end, subagent_stop; never on {}",
            event.as_str()
        );
        assert_eq!(hook(event, "", Some("scribe"), false).problem(), Some(expected), "{}", event.as_str());
    }
}

#[test]
fn run_and_agent_together_or_neither_are_refused() {
    assert_eq!(hook(CfgEvent::TurnEnd, "echo hi", Some("scribe"), false).problem().as_deref(), Some(NEEDS_ONE));
    assert_eq!(hook(CfgEvent::TurnEnd, "", None, false).problem().as_deref(), Some(NEEDS_ONE));
    assert_eq!(hook(CfgEvent::PreTool, "", None, false).problem().as_deref(), Some(NEEDS_ONE));
}

#[test]
fn an_agent_hook_with_fail_closed_is_refused() {
    assert_eq!(hook(CfgEvent::TurnEnd, "", Some("scribe"), true).problem().as_deref(), Some(NEVER_BLOCKS));
    assert_eq!(hook(CfgEvent::Checkpoint, "", Some("scribe"), false).problem(), None);
}

#[tokio::test]
async fn a_dropped_hook_shows_as_a_failed_status_row_and_never_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("started");
    let script = marker_script(tmp.path(), &marker);
    let both = hook(CfgEvent::TurnEnd, &script, Some("scribe"), false);
    assert_eq!(both.problem().as_deref(), Some(NEEDS_ONE));
    let runner = HookRunner::new(vec![both], tmp.path().to_path_buf(), None);
    let rows = runner.last();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].ok, "{:?}", rows[0]);
    assert_eq!(rows[0].detail.as_deref(), Some(NEEDS_ONE));
    assert!(!runner.wants(HookKind::TurnEnd, None));
    tokio::time::timeout(Duration::from_secs(30), runner.run(&turn_end("dropped"))).await.expect("the run is bounded");
    assert!(!marker.exists(), "a dropped hook started a process");
}

#[test]
fn workflow_hooks_rows_are_gone() {
    let registry = Registry::shared();
    let left: Vec<&str> = registry.all().iter().map(|k| k.path).filter(|p| p.starts_with("workflow.hooks.")).collect();
    assert!(left.is_empty(), "{left:?}");
    let agent = registry.get("hooks.agent").expect("the hooks.agent row");
    assert!(agent.trust, "hooks.agent must be trusted");
    assert_eq!(agent.doc, "Agent to start instead of a command; boundary events only");
    for key in ["hooks.event", "hooks.match", "hooks.run", "hooks.timeout_ms", "hooks.fail_closed"] {
        assert!(registry.get(key).is_some(), "{key}");
    }
}

#[test]
fn workflow_has_no_hooks_field() {
    let env = Env::new();
    env.global_toml("[[hooks]]\nevent = \"turn_end\"\nrun = \"echo hi\"\n");
    match env.try_load() {
        Err(config::ConfigError::Removed { key, to, .. }) => {
            assert_eq!(key, "workflow.hooks.event");
            assert_eq!(to.as_deref(), Some("hooks.event"));
        }
        Err(other) => panic!("not a Removed error: {other:?}"),
        Ok(_) => panic!("hooks in workflow.toml must fail to load"),
    }
    let (settings, _) = Env::new().load();
    let workflow = serde_json::to_value(&settings.workflow).unwrap();
    assert!(workflow.get("hooks").is_none(), "Workflow still has a hooks field");
}

#[tokio::test]
async fn a_config_hook_runs_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("started");
    let script = marker_script(tmp.path(), &marker);
    let runner = HookRunner::new(vec![hook(CfgEvent::TurnEnd, &script, None, false)], tmp.path().to_path_buf(), None);
    assert!(runner.wants(HookKind::TurnEnd, None));
    tokio::time::timeout(Duration::from_secs(30), runner.run(&turn_end("runs"))).await.expect("the run is bounded");
    assert!(marker.exists(), "the run hook did not start");
    assert!(runner.last()[0].ok, "{:?}", runner.last()[0]);
}

#[test]
fn the_stdin_json_of_checkpoint_has_its_fields() {
    let checkpoint = HookEvent::Checkpoint { session: session("j"), milestone: 3, commit: Some("abc123".into()) };
    let value = serde_json::to_value(&checkpoint).unwrap();
    assert_eq!(value["event"], "checkpoint");
    assert_eq!(value["milestone"], 3);
    assert_eq!(value["commit"], "abc123");
    let without = serde_json::to_value(HookEvent::Checkpoint { session: session("j"), milestone: 1, commit: None }).unwrap();
    assert!(without.get("commit").is_some_and(serde_json::Value::is_null), "{without}");
    let written = serde_json::to_value(HookEvent::MemoryWrite { session: session("j"), id: "mem-1".into(), kind: "decision".into() }).unwrap();
    assert_eq!((written["event"].as_str(), written["id"].as_str(), written["kind"].as_str()), (Some("memory_write"), Some("mem-1"), Some("decision")));
}
