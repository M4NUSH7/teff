//! A batched `code` call without a code index: `pattern` items answer, the others fail one by one.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::json;
use teff_core::code_tool::CodeTools;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Tool, ToolProvider};
use tools_common::*;

const AUTH: &str = "pub fn rotate(token: &str) -> String {\n    token.to_string()\n}\n\nfn helper() {\n    rotate(\"x\");\n}\n";

/// A project with one source file, and a `code` tool with `ops`; its context holds no index.
fn fixture() -> (Env, Arc<dyn Tool>) {
    let env = Env::new();
    env.write("src/auth.rs", AUTH);
    let code = CodeTools::with_nav_tools(None, true)
        .tools(&session_agent())
        .remove(0);
    (env, code)
}

#[tokio::test]
async fn a_pattern_only_batch_runs_without_an_index() {
    let (env, code) = fixture();
    let cx = env.cx("c1");
    assert!(cx.index.is_none());
    let input = json!({"ops": [{"op": "pattern", "pattern": "rotate($X)", "lang": "rust"}]});
    let out = run(&code, input, &cx).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(out.content.contains("src/auth.rs (1)"), "{}", out.content);
    assert!(out.content.contains("rotate(\"x\")"), "{}", out.content);
}

#[tokio::test]
async fn an_index_op_fails_alone_without_an_index() {
    let (env, code) = fixture();
    let cx = env.cx("c1");
    assert!(cx.index.is_none());
    let input = json!({"ops": [
        {"op": "pattern", "pattern": "rotate($X)", "lang": "rust"},
        {"op": "find", "query": "rotate"},
    ]});
    let out = run(&code, input, &cx).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(out.content.contains("src/auth.rs (1)"), "{}", out.content);
    assert!(
        out.content.contains("[2] failed: code index unavailable"),
        "{}",
        out.content
    );
}
