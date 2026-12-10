#![allow(clippy::await_holding_lock)]

use crate::tools_common;

use serde_json::json;
use teff_core::bench_live::Arm;
use teff_core::config::{Harness, HarnessCell};
use teff_core::tool::{ToolProvider, half_size_ok};
use tools_common::*;
use std::time::Duration;

#[tokio::test]
async fn compression_off_returns_full_repeated_reads_and_skips_shell_rewriting() {
    let env = Env::new();
    let harness = HarnessCell::default();
    let cx = |call: &str| {
        let mut cx = env.cx(call);
        cx.harness = harness.clone();
        cx
    };
    env.write("large.txt", &lines(2100));
    let tools = session_tools(&env);
    let read = tool(&tools, "read");
    assert!(half_size_ok(100, 50));
    let a = bounded(&read, json!({"path":"large.txt"}), &cx("r1")).await;
    assert!(!a.content.contains("2100\tline 2100"));
    let pointed = bounded(&read, json!({"path":"large.txt"}), &cx("r2")).await;
    assert!(pointed.content.contains("unchanged since"));
    let mut overlay = Harness::default();
    Arm::NoCompression.patch_harness(&mut overlay);
    harness.set(overlay);
    assert!(half_size_ok(100, 1));
    assert!(half_size_ok(0, 0));
    for call in ["r3", "r4"] {
        let full = bounded(&read, json!({"path":"large.txt"}), &cx(call)).await;
        assert!(full.content.contains("1\tline 1\n"));
        assert!(full.content.ends_with("2000\tline 2000\n[lines 1-2000 of 2100; read a range for more]"));
        assert!(full.compression.is_none());
    }
    let range = bounded(&read, json!({"path":"large.txt", "start_line":2099, "end_line":2100}), &cx("r5")).await;
    assert_eq!(range.content, "2099\tline 2099\n2100\tline 2100");
    #[cfg(unix)]
    let rtk = {
        let rtk = env.write("rtk", "#!/bin/sh\nprintf 'echo rewritten'\n");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&rtk, std::fs::Permissions::from_mode(0o755)).unwrap();
        rtk
    };
    #[cfg(windows)]
    let rtk = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tools/rtk.cmd");
    let tools = env.provider(rtk, &[]).tools(&session_agent());
    let shell = tool(&tools, "shell");
    let input = json!({"command":"echo original"});
    let actions = shell.actions(&input, &cx("s1")).unwrap();
    assert_eq!(actions[0].command.as_deref(), Some("echo original"));
    assert!(actions[0].ask.is_none());
    let out = bounded(&shell, input, &cx("s2")).await;
    assert_eq!(out.content, "exit 0\noriginal");
    assert!(out.compression.is_none());
    env.db.flush().unwrap();
    let problems: i64 = env.db.read(|c| Ok(c.query_row("SELECT count(*) FROM turn_facts WHERE detail LIKE '%rtk%'", [], |r| r.get(0))?)).unwrap();
    assert_eq!(problems, 0);
}

#[tokio::test]
async fn tools_read_compression_off_keeps_the_whole_file_cap_but_no_pointers() {
    let env = Env::new();
    let harness = HarnessCell::default();
    let cx = |call: &str| {
        let mut cx = env.cx(call);
        cx.harness = harness.clone();
        cx
    };
    env.write("big.txt", &lines(2500));
    let read = tool(&session_tools(&env), "read");
    let mut overlay = Harness::default();
    Arm::NoCompression.patch_harness(&mut overlay);
    harness.set(overlay);
    for call in ["c1", "c2"] {
        let out = bounded(&read, json!({"path": "big.txt"}), &cx(call)).await;
        assert!(out.content.ends_with("2000\tline 2000\n[lines 1-2000 of 2500; read a range for more]"));
        assert!(!out.content.contains("2001\tline 2001"));
        assert!(out.compression.is_none());
    }
}

async fn bounded(tool: &std::sync::Arc<dyn teff_core::tool::Tool>, input: serde_json::Value, cx: &teff_core::tool::ToolCx) -> teff_core::tool::ToolOutput {
    tokio::time::timeout(Duration::from_secs(10), run(tool, input, cx)).await.unwrap()
}
