//! `read` by symbol: the schema behind `index.nav_tools`, one symbol per call, ambiguity listed, never shaped.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::Outline;
use teff_core::index::CodeIndex;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::BuiltinTools;
use tools_common::*;

const AUTH: &str = "pub fn rotate(token: &str) -> String {\n    sign(token)\n}\n\npub fn sign(t: &str) -> String {\n    format!(\"{t}\")\n}\n";

/// The description of the `read` tool as the previous release wrote it.
const PREVIOUS_DESCRIPTION: &str = "Read a file or a stored blob; pass start_line and end_line for \
                              exact lines. Example: {\"path\": \"src/lib.rs\", \"start_line\": \
                              1, \"end_line\": 40}.";

/// The schema of the `read` tool as the previous release wrote it.
fn previous_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File path"},
            "blob": {"type": "string", "description": "sha256 of a stored blob"},
            "start_line": {"type": "integer", "minimum": 1,
                           "description": "First line, 1-based and inclusive; a whole read is capped at 2000 lines and a repeat read of an unchanged file returns a pointer"},
            "end_line": {"type": "integer", "minimum": 1, "description": "Last line, 1-based and inclusive"}
        }
    })
}

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
    read: Arc<dyn Tool>,
}

fn fixture(nav_tools: bool) -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", AUTH);
    env.write("src/a.rs", "pub fn twin() {\n    let _unique_body_marker = 1;\n}\n");
    env.write("src/b.rs", "pub fn pad() {}\n\npub fn twin() {\n    let _unique_body_marker = 2;\n}\n");
    let mut big = String::from("pub fn tiny() {}\n\npub fn long_one() {\n");
    for _ in 0..250 {
        big.push_str("    let _x = 1;\n");
    }
    big.push_str("}\n");
    env.write("src/big.rs", &big);
    let index = Arc::new(CodeIndex::open(env.db.clone(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    let builtin: BuiltinTools = env.provider(env.no_rtk(), &[]);
    builtin.set_nav_tools(nav_tools);
    builtin.read_shaper(Arc::new(Outline));
    let read = tool(&builtin.tools(&session_agent()), "read");
    Fixture { env, index, read }
}

impl Fixture {
    fn cx(&self) -> ToolCx {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        cx
    }

    async fn run(&self, input: Value) -> ToolOutput {
        run(&self.read, input, &self.cx()).await
    }

    fn id(&self, name: &str) -> String {
        self.index.find(name, 1).unwrap()[0].id.0.clone()
    }
}

#[test]
fn schema_unchanged_when_off() {
    let f = fixture(false);
    assert_eq!(f.read.def().description, PREVIOUS_DESCRIPTION);
    assert_eq!(f.read.def().schema, previous_schema());
}

#[tokio::test]
async fn symbol_reads_its_lines() {
    let f = fixture(true);
    assert!(f.read.def().schema["properties"].get("symbol").is_some(), "{}", f.read.def().schema);
    let s = f.index.find("rotate", 1).unwrap().remove(0);
    let out = f.run(json!({"symbol": "rotate"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let header = format!("{}:{}-{} {}", s.file, s.start_line, s.end_line, s.qualified);
    assert_eq!(
        out.content,
        format!("{header}\n1\tpub fn rotate(token: &str) -> String {{\n2\t    sign(token)\n3\t}}")
    );
}

#[tokio::test]
async fn id_with_and_without_prefix() {
    let f = fixture(true);
    let id = f.id("rotate");
    let by_name = f.run(json!({"symbol": "rotate"})).await;
    let by_id = f.run(json!({"symbol": id})).await;
    let by_typed_id = f.run(json!({"symbol": format!("sym:{id}")})).await;
    assert_eq!(by_name.status, ToolStatus::Ok, "{}", by_name.content);
    assert_eq!(by_id.content, by_name.content);
    assert_eq!(by_typed_id.content, by_name.content);
}

#[tokio::test]
async fn ambiguous_name_lists_candidates() {
    let f = fixture(true);
    let ids: Vec<String> = f.index.resolve_name("twin").unwrap().into_iter().map(|s| s.id.0).collect();
    assert_eq!(ids.len(), 2);
    let out = f.run(json!({"symbol": "twin"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(out.content.contains("pass path or id to choose one"), "{}", out.content);
    for id in &ids {
        assert!(out.content.contains(id.as_str()), "{id} missing from {}", out.content);
    }
    assert!(out.content.contains("src/a.rs") && out.content.contains("src/b.rs"), "{}", out.content);
    assert!(!out.content.contains("_unique_body_marker"), "no source is read: {}", out.content);
}

#[tokio::test]
async fn path_narrows_the_name() {
    let f = fixture(true);
    let s = f.index.resolve_name("twin").unwrap().into_iter().find(|s| s.file == "src/b.rs").unwrap();
    let out = f.run(json!({"symbol": "twin", "path": "src/b.rs"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(out.content.starts_with(&format!("src/b.rs:{}-{} {}", s.start_line, s.end_line, s.qualified)), "{}", out.content);
    assert!(out.content.contains("_unique_body_marker = 2"), "{}", out.content);
    assert!(!out.content.contains("src/a.rs") && !out.content.contains("_unique_body_marker = 1"), "{}", out.content);
}

#[tokio::test]
async fn unknown_symbol_fails() {
    let f = fixture(true);
    let out = f.run(json!({"symbol": "nosuchthing"})).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(out.content.contains("no symbol named nosuchthing"), "{}", out.content);
}

#[tokio::test]
async fn no_index_fails_with_hint() {
    let f = fixture(true);
    let out = run(&f.read, json!({"symbol": "rotate"}), &f.env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(out.content.contains("start_line") && out.content.contains("end_line"), "{}", out.content);
}

#[tokio::test]
async fn symbol_read_is_never_shaped() {
    let f = fixture(true);
    let whole = f.run(json!({"path": "src/big.rs"})).await;
    assert!(whole.content.starts_with("[outline of src/big.rs"), "the shaper is active: {}", whole.content);
    let out = f.run(json!({"symbol": "tiny"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(!out.content.contains("[outline"), "{}", out.content);
    assert!(out.content.contains("\n1\tpub fn tiny() {}"), "{}", out.content);
}

#[tokio::test]
async fn blob_and_symbol_exclusive() {
    let f = fixture(true);
    let out = f.run(json!({"blob": "abc", "symbol": "rotate"})).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(out.content.contains("blob") && out.content.contains("symbol"), "{}", out.content);
}

#[tokio::test]
async fn off_refuses_symbol() {
    let f = fixture(false);
    let alone = f.run(json!({"symbol": "rotate"})).await;
    assert_eq!(alone.status, ToolStatus::Failed);
    assert_eq!(alone.content, "give exactly one of `path` and `blob`");
    let beside_path = f.run(json!({"symbol": "rotate", "path": "src/auth.rs"})).await;
    assert_eq!(beside_path.status, ToolStatus::Failed, "{}", beside_path.content);
}
