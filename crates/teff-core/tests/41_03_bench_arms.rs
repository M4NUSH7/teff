//! The arms `savers-off` and `code-off`, and the `code` tool that the index setting removes.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use teff_core::bench_arms::{Arm, Component, checklist};
use teff_core::config::{Config, Harness};
use teff_core::protocol::{Event, Op, PermissionMode};
use teff_core::session::{Approvals, BuilderFn, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_store::TeffHome;

/// The two new arms are looked up by id so this file builds before the arms exist.
fn arm(id: &str) -> Arm {
    id.parse::<Arm>().unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn every_lists_twelve_arms_and_the_new_ids_parse() {
    assert_eq!(Arm::EVERY.len(), 12);
    let ids = Arm::EVERY.map(Arm::id);
    assert_eq!(ids[10..], ["savers-off", "code-off"]);
    assert_eq!(arm("savers-off").id(), "savers-off");
    assert_eq!(arm("code-off").id(), "code-off");
    assert_eq!(Arm::ALL, [Arm::Baseline, Arm::NoCompression]);
}

#[test]
fn savers_off_turns_all_seven_switches_off() {
    let savers_off = arm("savers-off");
    let mut harness = Harness::default();
    savers_off.patch_harness(&mut harness);
    let seven = [harness.rtk, harness.cut, harness.read_trim, harness.search_shape, harness.stubs, harness.compaction, harness.memory_inject];
    assert_eq!(seven, [false; 7]);
    assert_eq!(harness.prompt, Harness::default().prompt);
    assert!(!savers_off.compression());
}

#[test]
fn no_compression_still_turns_four_switches_off() {
    let mut harness = Harness::default();
    Arm::NoCompression.patch_harness(&mut harness);
    assert_eq!([harness.rtk, harness.cut, harness.read_trim, harness.search_shape], [false; 4]);
    assert!(harness.stubs && harness.compaction && harness.memory_inject);
    assert!(!Arm::NoCompression.compression());
    // The new arm differs from it on exactly those three switches.
    let mut all = Harness::default();
    arm("savers-off").patch_harness(&mut all);
    assert!(!all.stubs && !all.compaction && !all.memory_inject);
}

#[test]
fn only_code_off_changes_the_config() {
    let code_off = arm("code-off");
    let mut config = Config::default();
    assert!(config.index.enabled);
    code_off.patch_config(&mut config);
    assert!(!config.index.enabled);
    let mut expected = Config::default();
    expected.index.enabled = false;
    assert_eq!(config, expected, "code-off changes index.enabled and nothing else");
    for other in Arm::EVERY.into_iter().filter(|a| *a != code_off) {
        let mut config = Config::default();
        other.patch_config(&mut config);
        assert_eq!(config, Config::default(), "{other:?}");
    }
}

#[test]
fn both_new_arms_are_tool_guidance() {
    let (savers_off, code_off) = (arm("savers-off"), arm("code-off"));
    assert_eq!(savers_off.component(), Some(Component::ToolGuidance));
    assert_eq!(code_off.component(), Some(Component::ToolGuidance));
    let row = checklist().into_iter().find(|r| r.component == Component::ToolGuidance).expect("a Tool guidance row");
    assert_eq!(row.arms, [Arm::NoCompression, savers_off, code_off]);
}

/// The tool names of the first request a session sends, with the index setting on or off.
async fn first_request_tools(index_enabled: bool) -> Vec<String> {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("lib.rs"), "pub fn one() {}\n").unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    home.ensure().unwrap();
    fs::write(home.config_toml(), "[judge]\nmode = 'auto'\nconsent.google = false\nconsent.jev = false\n").unwrap();
    let mut prepared = prepare_in(home, &root).unwrap();
    prepared.settings.config.index.enabled = index_enabled;
    let script = Arc::new(ScriptedProvider::new(vec![text_reply("PASS")]));
    let seen = script.clone();
    let builder: BuilderFn = Box::new(move |b| {
        b.models(Arc::new(StaticModels::new(script)));
        b.pipeline(Arc::new(teff_core::engine::DirectPipeline));
    });
    let options = SessionOptions { approvals: Approvals::DenyAll, mode: Some(PermissionMode::Auto), builder: Some(builder), ..Default::default() };
    let (mut front, handle) = open(prepared, options).unwrap();
    let turn = tokio::time::timeout(Duration::from_secs(60), async {
        let mut sent = false;
        while let Some(event) = front.events.recv().await {
            match event {
                Event::TurnEnded { .. } | Event::SessionEnded => break,
                Event::Error { message } if !sent => panic!("the session failed to start: {message}"),
                _ => {}
            }
            if !sent {
                front.ops.send(Op::UserPrompt { text: "Answer PASS.".into(), images: Vec::new() }).await.unwrap();
                sent = true;
            }
        }
    })
    .await;
    let _ = front.ops.send(Op::Shutdown).await;
    let _ = tokio::time::timeout(Duration::from_secs(30), handle.wait()).await;
    turn.expect("the turn ended in time");
    let requests = seen.requests();
    let first = requests.first().expect("the session sent a request");
    first.tools.iter().map(|t| t.name.clone()).collect()
}

#[tokio::test]
async fn code_tool_is_listed_with_the_index_on_and_absent_with_it_off() {
    let on = first_request_tools(true).await;
    assert!(on.iter().any(|name| name == "code"), "index on: the first request lists {on:?}");
    let off = first_request_tools(false).await;
    assert!(!off.iter().any(|name| name == "code"), "index off: the first request lists {off:?}");
}

#[test]
fn describe_names_the_overlay() {
    assert!(arm("savers-off").describe().contains("memory_inject"));
    assert!(arm("code-off").describe().contains("index.enabled=false"));
}
