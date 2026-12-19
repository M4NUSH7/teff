//! Several operations in one `code` call: the schema behind `index.nav_tools`, answers in order, failures kept apart, one permission action.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{ActionKind, Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::{BuiltinTools, SearchFilter};
use tools_common::*;

const AUTH: &str = "pub fn rotate(token: &str) -> String {\n    sign(token)\n}\n\npub fn sign(t: &str) -> String {\n    format!(\"{t}\")\n}\n\nfn helper() {\n    rotate(\"x\");\n}\n";

/// The description of the `code` tool with `index.nav_tools` off.
const PREVIOUS_DESCRIPTION: &str = "Query the code index with one operation: map, find, show, callers, callees or pattern.\n\
                              path: the shortest chain from id to `to`, at most 8 steps.\n\
                              affected: what reaches id, then the tests to run.\n\
                              explain: one card for a symbol.\n\
                              file: one card for a file.\n\
                              query: the best nodes for a topic within budget tokens.\n\
                              hubs: the most connected nodes by in, out or total.\n\
                              history: every change of a file or symbol.\n\
                              diff: the hunks of a file in a commit, or the uncommitted change.\n\
                              Rows start with an id that code and memory open accept; find also takes tag:<name>. \
                              Example: {\"op\": \"find\", \"query\": \"main\"}.";

/// The schema of the `code` tool with `index.nav_tools` off.
fn previous_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "op": {"type": "string", "enum": ["map", "find", "show", "callers", "callees", "pattern", "path", "affected", "explain", "file", "query", "hubs", "history", "diff"]},
            "path": {"type": "string", "description": "map: folder or file to map; file, diff: the file"},
            "budget": {"type": "integer", "minimum": 100, "maximum": 8000,
                       "description": "map: token budget, default 1500; query: default 600, at most 2000"},
            "query": {"type": "string", "description": "find: name, signature text or tag:<name>; query: the topic"},
            "id": {"type": "string", "description": "show, callers, callees: symbol id; path, affected, explain, history: id, path or name"},
            "to": {"type": "string", "description": "path: where the chain ends"},
            "by": {"type": "string", "enum": ["in", "out", "total"], "description": "hubs: edges counted, default total"},
            "commit": {"type": "string", "description": "diff: the commit; none shows the uncommitted change"},
            "before": {"type": "string", "description": "history: only changes older than this commit"},
            "from_line": {"type": "integer", "minimum": 1, "description": "diff: first line of a long diff to show"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 100,
                      "description": "find: most symbols, default 20"},
            "pattern": {"type": "string", "description": "pattern: code with $X, $$$X and $_; exclusive with rule"},
            "rule": {"type": "string", "description": "pattern: one TOML rule; exclusive with pattern"},
            "lang": {"type": "string", "enum": ["rust", "typescript", "tsx", "javascript", "python", "go"],
                     "description": "pattern: target language; default from file extension or rule languages"},
            "fix": {"type": "string", "description": "pattern: replacement template, preview only"}
        },
        "required": ["op"]
    })
}

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<dyn Tool>,
    builtin: Arc<BuiltinTools>,
}

fn fixture(nav_tools: bool) -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", AUTH);
    env.write("src/web/page.rs", "pub fn render() -> String {\n    String::new()\n}\n");
    let index = Arc::new(CodeIndex::open(env.code_db(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    let builtin = Arc::new(env.provider(env.no_rtk(), &[]));
    let code = CodeTools::with_nav_tools(Some(builtin.clone()), nav_tools)
        .tools(&session_agent())
        .remove(0);
    Fixture { env, index, code, builtin }
}

impl Fixture {
    fn cx(&self) -> ToolCx {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        cx
    }

    async fn run(&self, input: Value) -> ToolOutput {
        run(&self.code, input, &self.cx()).await
    }

    fn id(&self, name: &str) -> String {
        self.index.find(name, 1).unwrap()[0].id.0.clone()
    }
}

#[test]
fn schema_unchanged_when_off() {
    let f = fixture(false);
    assert_eq!(f.code.def().description, PREVIOUS_DESCRIPTION);
    assert_eq!(f.code.def().schema, previous_schema());
}

#[test]
fn schema_has_ops_when_on() {
    let f = fixture(true);
    let ops = &f.code.def().schema["properties"]["ops"];
    assert_eq!(ops["type"], "array", "{ops}");
    assert_eq!(ops["maxItems"], 8, "{ops}");
    assert_eq!(ops["minItems"], 1, "{ops}");
}

#[tokio::test]
async fn batch_answers_in_order() {
    let f = fixture(true);
    let id = f.id("rotate");
    let out = f
        .run(json!({"ops": [
            {"op": "find", "query": "rotate"},
            {"op": "show", "id": id},
            {"op": "callers", "id": id},
        ]}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let headers = [
        "[1] find rotate".to_string(),
        format!("[2] show {id}"),
        format!("[3] callers {id}"),
    ];
    let at: Vec<usize> = headers
        .iter()
        .map(|h| out.content.find(h.as_str()).unwrap_or_else(|| panic!("no `{h}` in {}", out.content)))
        .collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "sections out of order: {at:?}");
    assert!(out.content.contains("\n\n[2] show"), "a blank line between items: {}", out.content);
    assert!(out.content.contains("pub fn rotate(token: &str) -> String"), "{}", out.content);
}

#[tokio::test]
async fn one_failure_does_not_spoil_the_rest() {
    let f = fixture(true);
    let id = f.id("rotate");
    let out = f
        .run(json!({"ops": [
            {"op": "find", "query": "rotate"},
            {"op": "show", "id": "nosuchid"},
            {"op": "callers", "id": id},
        ]}))
        .await;
    assert!(out.content.contains("[2] failed"), "{}", out.content);
    assert!(out.content.contains("[1] find rotate"), "{}", out.content);
    assert!(out.content.contains(&format!("[3] callers {id}")), "{}", out.content);
    assert!(out.content.contains("src/auth.rs"), "the find answer is kept: {}", out.content);
}

#[tokio::test]
async fn op_and_ops_together_refused() {
    let f = fixture(true);
    let out = f
        .run(json!({"op": "find", "query": "rotate", "ops": [{"op": "find", "query": "sign"}]}))
        .await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(out.content.starts_with("give op or ops, not both"), "{}", out.content);
}

#[tokio::test]
async fn empty_and_oversize_refused() {
    let f = fixture(true);
    let empty = f.run(json!({"ops": []})).await;
    assert_eq!(empty.status, ToolStatus::Failed);
    assert!(empty.content.contains('8'), "the limit is named: {}", empty.content);
    let nine: Vec<Value> = (0..9).map(|_| json!({"op": "find", "query": "rotate"})).collect();
    let many = f.run(json!({"ops": nine})).await;
    assert_eq!(many.status, ToolStatus::Failed);
    assert!(many.content.contains('8'), "the limit is named: {}", many.content);
}

#[tokio::test]
async fn ops_refused_when_off() {
    let f = fixture(false);
    let out = f
        .run(json!({"op": "find", "query": "rotate", "ops": [{"op": "find", "query": "sign"}]}))
        .await;
    assert_eq!(out.status, ToolStatus::Failed, "{}", out.content);
    assert!(out.content.contains("ops"), "{}", out.content);
}

/// Waits inside `find` until two calls are in it together, or gives up after a few seconds.
struct Meet {
    inside: Mutex<usize>,
    together: Condvar,
    gave_up: AtomicBool,
    calls: AtomicUsize,
}

impl SearchFilter for Meet {
    #[allow(clippy::type_complexity)]
    fn take(&self, _pattern: &str) -> Option<(String, Arc<dyn Fn(&str) -> bool + Send + Sync>)> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut inside = self.inside.lock().unwrap();
        *inside += 1;
        self.together.notify_all();
        let (inside, timeout) = self
            .together
            .wait_timeout_while(inside, Duration::from_secs(5), |n| *n < 2)
            .unwrap();
        drop(inside);
        if timeout.timed_out() {
            self.gave_up.store(true, Ordering::SeqCst);
        }
        None
    }
}

#[tokio::test]
async fn batch_runs_at_the_same_time() {
    let f = fixture(true);
    let meet = Arc::new(Meet {
        inside: Mutex::new(0),
        together: Condvar::new(),
        gave_up: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    f.builtin.search_filter(meet.clone());
    let out = f
        .run(json!({"ops": [
            {"op": "find", "query": "rotate"},
            {"op": "find", "query": "sign"},
        ]}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(meet.calls.load(Ordering::SeqCst), 2);
    assert!(!meet.gave_up.load(Ordering::SeqCst), "the two items did not run together");
}

#[tokio::test]
async fn one_action_for_a_batch() {
    let f = fixture(true);
    let actions = f
        .code
        .actions(
            &json!({"ops": [
                {"op": "find", "query": "rotate"},
                {"op": "map", "path": "src/web"},
            ]}),
            &f.cx(),
        )
        .unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, ActionKind::Read);
    assert_eq!(actions[0].paths, vec![f.env.root.clone(), f.cx().resolve("src/web")]);
}
