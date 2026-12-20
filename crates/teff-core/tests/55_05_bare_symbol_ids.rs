//! Frozen tests of bare symbol ids: the id a `code find` row prints opens its card.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::memory::tools::MemoryTools;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Tool, ToolCx, ToolOutput, ToolProvider};
use tools_common::*;

const AUTH: &str = "pub fn rotate(token: &str) -> String {\n    sign(token)\n}\n\npub fn sign(t: &str) -> String {\n    format!(\"{t}\")\n}\n";

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<dyn Tool>,
    memory: Arc<dyn Tool>,
}

/// An indexed project with `index.typed_ids` false.
fn fixture() -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", AUTH);
    let index = Arc::new(CodeIndex::open(env.code_db(), env.root.clone()).unwrap());
    index.set_typed_ids(false);
    index.rebuild().unwrap();
    let code = CodeTools::new(None).tools(&session_agent()).remove(0);
    let memory = MemoryTools::new(env.db.clone(), env.root.clone(), env.settings.clone()).tools(&session_agent()).remove(0);
    Fixture { env, index, code, memory }
}

impl Fixture {
    fn cx(&self) -> ToolCx {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        cx
    }

    async fn open(&self, id: &str) -> ToolOutput {
        run(&self.memory, json!({"op": "open", "id": id}), &self.cx()).await
    }

    /// The id the `code find` row of `name` prints.
    async fn printed_id(&self, name: &str) -> String {
        let input: Value = json!({"op": "find", "query": name});
        let out = run(&self.code, input, &self.cx()).await;
        assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
        out.content.split_whitespace().next().unwrap_or_default().to_string()
    }
}

#[tokio::test]
async fn the_bare_id_of_a_find_row_opens_the_same_card_as_the_typed_one() {
    let f = fixture();
    let id = f.printed_id("rotate").await;
    assert_eq!(id, f.index.find("rotate", 1).unwrap()[0].id.0, "the row prints the bare id");

    let typed = f.open(&format!("sym:{id}")).await;
    assert_eq!(typed.status, ToolStatus::Ok, "{}", typed.content);
    let bare = f.open(&id).await;
    assert_eq!(bare.status, ToolStatus::Ok, "{}", bare.content);
    assert_eq!(bare.content, typed.content);
    assert!(bare.content.contains(&format!("sym:{id}")) && bare.content.contains("f:src/auth.rs:1-3"), "{}", bare.content);

    let unknown = f.open("banana").await;
    assert_eq!(unknown.status, ToolStatus::Failed, "{}", unknown.content);
    assert_eq!(unknown.content, "no record for banana; use ask to find it");
}
