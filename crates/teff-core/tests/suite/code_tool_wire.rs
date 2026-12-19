//! `code_tool::install` through the wiring list: a session offers `code`, outlines a large
//! first read and collapses a first search.

use crate::loop_common;

use std::time::Duration;

use loop_common::*;
use serde_json::json;
use teff_core::index::CodeIndex;
use teff_core::protocol::{Event, ToolStatus};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_provider::Part;

fn big_file() -> String {
    (0..30)
        .map(|i| {
            format!(
                "pub fn step_{i}(a: u32) -> u32 {{\n    let value_b = a.wrapping_add({i}); // add\n    let value_c = value_b.wrapping_mul(2); // double\n    let value_d = value_c.wrapping_sub(1); // trim\n    let value_e = value_d.wrapping_add(a); // mix\n    let value_f = value_e / 3; // shrink\n    value_f\n}}\n\n"
            )
        })
        .collect()
}

async fn wait_indexed(index: &CodeIndex, path: &str) {
    for _ in 0..200 {
        if index.is_indexed(path).unwrap_or(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{path} was never indexed");
}

#[tokio::test]
async fn code_install_offers_the_tool_and_shapes_read_and_search() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    std::fs::write(env.root.join("src/big.rs"), big_file()).unwrap();
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("r1", "read", json!({"path": "src/big.rs"})),
                ("s1", "search", json!({"pattern": "let value"})),
                ("c1", "code", json!({"op": "find", "query": "step_7"})),
            ],
        ),
        text_reply("done"),
    ]);
    let (mut front, handle) =
        engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    started(&mut front).await;
    let index = CodeIndex::open(env.code_db(), env.root.clone()).unwrap();
    wait_indexed(&index, "src/big.rs").await;

    let events = run_turn(&mut front, "look around").await;
    finish(front, handle).await;

    let statuses: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ToolFinished { call, status, .. } => Some((call.0.clone(), *status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [
            ("r1".to_string(), ToolStatus::Ok),
            ("s1".to_string(), ToolStatus::Ok),
            ("c1".to_string(), ToolStatus::Ok)
        ]
    );
    let requests = script.requests();
    let results: Vec<String> = requests[1]
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3);
    assert!(
        results[0].starts_with("[outline of src/big.rs, 270 lines;"),
        "{}",
        results[0]
    );
    assert!(
        results[1].ends_with("[100 hits collapsed to 20 symbols; search again for raw lines]\n[50 more hits not shown]"),
        "{}",
        results[1]
    );
    assert!(
        results[2].contains("| symbol | - | pub fn step_7(a: u32) -> u32 | f:src/big.rs:64-71"),
        "{}",
        results[2]
    );
}
