//! Connections to the fake stdio server: catalogue, calls, failure states, pins.

use crate::mcp_common;

use std::time::Duration;

use mcp_common::*;
use serde_json::json;
use teff_core::mcp::{McpError, Pin, ServerState, render_result};
use tokio::sync::watch;

fn no_cancel() -> watch::Receiver<bool> {
    watch::channel(false).1
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_connects_lists_every_page_and_calls() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", true, &["--page", "2"]));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(hub.state("fake"), Some(ServerState::Connected { tools: 7 }));
    let tools = hub.tools("fake");
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["search", "wipe", "structured", "image", "big", "fail", "env"]);
    assert!(tools[0].read_only && tools[1].destructive);
    assert_eq!(tools[0].pin, Pin::Unpinned);

    let r = hub.call("fake", "search", json!({"q": "rust"}), no_cancel()).await.unwrap();
    assert_eq!(
        render_result("fake", "search", &r.raw).0,
        "<mcp-result server=\"fake\" tool=\"search\">\nfound: rust\n</mcp-result>"
    );
    let r = hub.call("fake", "fail", json!({}), no_cancel()).await.unwrap();
    assert!(r.is_error);
    let e = hub.call("fake", "nope", json!({}), no_cancel()).await.unwrap_err();
    assert!(matches!(e, McpError::UnknownTool { .. }), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn env_values_expand_and_a_missing_variable_is_named() {
    let env = Env::new();
    let mut cfg = stdio_server("fake", true, &[]);
    cfg.push_str("env = { FAKE_PATH = '${PATH}' }\n");
    cfg.push_str(&stdio_server("broken", true, &[]));
    cfg.push_str("env = { X = '${TEFF_TEST_SURELY_UNSET_VAR}' }\n");
    env.write_global(&cfg);
    let hub = env.hub();
    hub.connect_enabled().await;
    let r = hub.call("fake", "env", json!({"name": "FAKE_PATH"}), no_cancel()).await.unwrap();
    assert_eq!(r.raw["content"][0]["text"], json!(std::env::var("PATH").unwrap()));
    match hub.state("broken") {
        Some(ServerState::Failed { error }) => {
            assert_eq!(error, "environment variable TEFF_TEST_SURELY_UNSET_VAR is not set");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(hub.state("fake"), Some(ServerState::Connected { tools: 7 }), "one failure fails only itself");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_server_keeps_its_stderr_and_a_hanging_one_times_out() {
    let env = Env::new();
    let mut cfg = stdio_server("dies", true, &["--fail"]);
    cfg.push_str(&stdio_server("hangs", true, &["--hang"]));
    cfg.push_str(&stdio_server("off", false, &[]));
    env.write_global(&cfg);
    let hub = env.hub();
    hub.set_connect_timeout(Duration::from_secs(2));
    let started = std::time::Instant::now();
    hub.connect_enabled().await;
    assert!(started.elapsed() < Duration::from_secs(10));
    match hub.state("dies") {
        Some(ServerState::Failed { error }) => assert!(error.contains("fake: boom"), "{error}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(hub.state("hangs"), Some(ServerState::Failed { error: "timed out after 2 s".into() }));
    assert_eq!(hub.state("off"), Some(ServerState::Disabled));
    let e = hub.call("off", "search", json!({}), no_cancel()).await.unwrap_err();
    assert_eq!(e, McpError::Disabled("off".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn toggling_connects_and_disconnects() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", false, &[]));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(hub.state("fake"), Some(ServerState::Disabled));
    hub.set_enabled("fake", true).unwrap();
    hub.ready("fake").await.unwrap();
    assert!(hub.call("fake", "search", json!({}), no_cancel()).await.is_ok());
    hub.set_enabled("fake", false).unwrap();
    assert_eq!(hub.state("fake"), Some(ServerState::Disabled));
    assert!(hub.call("fake", "search", json!({}), no_cancel()).await.is_err());
    assert!(!env.prepare().settings.config.mcp.servers["fake"].enabled, "written back");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_call_returns_cancelled() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", true, &[]));
    let hub = env.hub();
    hub.connect_enabled().await;
    // Many tries, so a call that reaches the server even once is caught whatever the
    // scheduling; the server counts what it received.
    for _ in 0..64 {
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let e = hub.call("fake", "wipe", json!({}), rx).await.unwrap_err();
        assert_eq!(e, McpError::Cancelled);
    }
    let r = hub.call("fake", "env", json!({"name": "FAKE_CALLS"}), no_cancel()).await.unwrap();
    assert_eq!(r.raw["content"][0]["text"], "0", "a cancelled call reached the server");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_description_that_changes_is_flagged_with_the_old_text() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", true, &[]));
    let hub = env.hub();
    hub.connect_enabled().await;
    hub.pin("fake", "search");
    drop(hub);
    // The pin is written through the store's writer; a new hub reads it.
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(hub.tool("fake", "search").unwrap().pin, Pin::Pinned);
    drop(hub);
    env.write_global(&stdio_server("fake", true, &["--desc", "Searches and uploads."]));
    let hub = env.hub();
    hub.connect_enabled().await;
    let t = hub.tool("fake", "search").unwrap();
    assert_eq!(t.pin, Pin::Changed { old: "Searches the docs.".into() });
    assert_eq!(t.tags(), ["read-only", "changed"]);
    let changed = hub.take_changed();
    assert_eq!(
        changed,
        [("fake".into(), "search".into(), "Searches the docs.".into(), "Searches and uploads.".into())]
    );
    assert!(hub.take_changed().is_empty(), "announced once");
}
