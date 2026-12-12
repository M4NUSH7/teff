//! Open findings of the first navigation wave: batched `map` paths in the permission action, the ambiguous-symbol total.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::{CodeTools, Outline};
use teff_core::index::CodeIndex;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{ActionKind, Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::BuiltinTools;
use tools_common::*;

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<dyn Tool>,
    read: Arc<dyn Tool>,
}

/// A project with `twins` files that each define `twin`.
fn fixture(twins: usize) -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", "pub fn rotate(token: &str) -> String {\n    token.to_string()\n}\n");
    env.write("src/web/page.rs", "pub fn render() -> String {\n    String::new()\n}\n");
    env.write("lib/util.rs", "pub fn helper() {}\n");
    for i in 0..twins {
        env.write(&format!("src/twin_{i:02}.rs"), "pub fn twin() {}\n");
    }
    let index = Arc::new(CodeIndex::open(env.db.clone(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    let builtin = Arc::new(env.provider(env.no_rtk(), &[]));
    builtin.set_nav_tools(true);
    builtin.read_shaper(Arc::new(Outline));
    let read = tool(&builtin.tools(&session_agent()), "read");
    let code = CodeTools::with_nav_tools(Some(builtin.clone()), true)
        .tools(&session_agent())
        .remove(0);
    Fixture { env, index, code, read }
}

impl Fixture {
    fn cx(&self) -> ToolCx {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        cx
    }

    async fn read(&self, input: Value) -> ToolOutput {
        run(&self.read, input, &self.cx()).await
    }
}

#[test]
fn a_batch_asks_for_each_mapped_path() {
    let f = fixture(0);
    let cx = f.cx();
    let actions = f
        .code
        .actions(
            &json!({"ops": [
                {"op": "find", "query": "rotate"},
                {"op": "map", "path": "src/web"},
                {"op": "map", "path": "lib"},
                {"op": "map", "path": "src/web"},
            ]}),
            &cx,
        )
        .unwrap();
    assert_eq!(actions.len(), 1, "one prompt for the whole batch");
    assert_eq!(actions[0].kind, ActionKind::Read);
    assert_eq!(actions[0].paths, vec![cx.root.clone(), cx.resolve("src/web"), cx.resolve("lib")]);
}

#[test]
fn a_batch_without_map_paths_asks_for_the_root() {
    let f = fixture(0);
    let cx = f.cx();
    let actions = f
        .code
        .actions(
            &json!({"ops": [
                {"op": "find", "query": "rotate"},
                {"op": "map"},
            ]}),
            &cx,
        )
        .unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].paths, std::slice::from_ref(&cx.root));
}

#[tokio::test]
async fn ambiguous_total_counts_before_the_cap() {
    let f = fixture(10);
    assert_eq!(f.index.resolve_name("twin").unwrap().len(), 10);
    let out = f.read(json!({"symbol": "twin"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.summary.as_deref(), Some("10 symbols named twin"));
    let listed = out.content.lines().filter(|l| l.contains("src/twin_")).count();
    assert_eq!(listed, 8, "{}", out.content);
    assert!(
        out.content.ends_with("2 more not shown\npass path or id to choose one"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn ambiguous_under_the_cap_is_unchanged() {
    let f = fixture(3);
    let out = f.read(json!({"symbol": "twin"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.summary.as_deref(), Some("3 symbols named twin"));
    assert!(!out.content.contains("more not shown"), "{}", out.content);
    assert!(out.content.ends_with("pass path or id to choose one"), "{}", out.content);
}
