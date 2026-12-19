//! The `code` tool: the five operations on a small project, argument limits, the filter
//! hook, and the unavailable index.

use crate::tools_common;

use std::sync::Arc;

use serde_json::json;
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::protocol::ToolStatus;
use teff_core::tokens;
use teff_core::tool::{ActionKind, Tool, ToolCx, ToolProvider};
use teff_core::tools::{BuiltinTools, SearchFilter};
use tools_common::*;

const AUTH: &str = "pub fn rotate(token: &str) -> String {\n    sign(token)\n}\n\npub fn sign(t: &str) -> String {\n    format!(\"{t}\")\n}\n\nfn helper() {\n    rotate(\"x\");\n}\n";

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<dyn Tool>,
    provider: CodeTools,
    builtin: Arc<BuiltinTools>,
}

fn fixture() -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", AUTH);
    env.write(
        "src/web/page.rs",
        "pub fn render() -> String {\n    String::new()\n}\n",
    );
    env.write("notes.txt", "not code\n");
    let index = Arc::new(CodeIndex::open(env.code_db(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    let builtin = Arc::new(env.provider(env.no_rtk(), &[]));
    let provider = CodeTools::new(Some(builtin.clone()));
    let code = provider.tools(&session_agent()).remove(0);
    Fixture {
        env,
        index,
        code,
        provider,
        builtin,
    }
}

impl Fixture {
    fn cx(&self, call: &str) -> ToolCx {
        let mut cx = self.env.cx(call);
        cx.index = Some(self.index.clone());
        cx
    }

    async fn run(&self, input: serde_json::Value) -> teff_core::tool::ToolOutput {
        run(&self.code, input, &self.cx("c1")).await
    }

    fn id(&self, name: &str) -> String {
        self.index.find(name, 1).unwrap()[0].id.0.clone()
    }
}

#[tokio::test]
async fn code_map_lists_symbols_with_a_footer() {
    let f = fixture();
    let out = f.run(json!({"op": "map"})).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert!(out.content.contains("src/auth.rs"), "{}", out.content);
    assert!(out.content.contains("pub fn rotate(token: &str) -> String"));
    let footer = out.content.lines().last().unwrap();
    assert!(
        footer.starts_with("[4 of 4 symbols, ") && footer.ends_with(" tokens]"),
        "{footer}"
    );
}

#[tokio::test]
async fn code_map_path_scopes_the_map() {
    let f = fixture();
    let out = f.run(json!({"op": "map", "path": "src/web"})).await;
    assert!(out.content.contains("src/web/page.rs"));
    assert!(!out.content.contains("src/auth.rs"));
    assert!(out.content.contains("[1 of 1 symbols, "));
}

#[tokio::test]
async fn code_map_budget_is_bounded_to_100_and_8000_tokens() {
    let f = fixture();
    // Enough symbols that 100 tokens cannot show them all.
    let mut src = String::new();
    for i in 0..120 {
        src.push_str(&format!("pub fn generated_function_number_{i}(argument: usize) -> usize {{\n    argument + {i}\n}}\n"));
    }
    f.env.write("src/many.rs", &src);
    f.index.rebuild().unwrap();

    let tiny = f.run(json!({"op": "map", "budget": 1})).await;
    let body = tiny.content.rsplit_once('\n').unwrap().0;
    assert!(
        tokens::count(body) <= 100,
        "a budget below 100 is raised to 100"
    );
    assert!(
        !tiny.content.contains("[124 of 124"),
        "{}",
        tiny.content.lines().last().unwrap()
    );

    let huge = f.run(json!({"op": "map", "budget": 1_000_000})).await;
    let body = huge.content.rsplit_once('\n').unwrap().0;
    assert!(
        tokens::count(body) <= 8000,
        "a budget above 8000 is lowered to 8000"
    );
    assert!(
        huge.content.contains("[124 of 124 symbols"),
        "{}",
        huge.content.lines().last().unwrap()
    );
}

#[tokio::test]
async fn code_find_prints_one_line_per_symbol() {
    let f = fixture();
    let out = f.run(json!({"op": "find", "query": "rotate"})).await;
    assert_eq!(out.status, ToolStatus::Ok);
    let id = f.id("rotate");
    assert_eq!(out.content.lines().count(), 1, "{}", out.content);
    assert!(
        out.content.starts_with(&format!("{id} | symbol | - | pub fn rotate(token: &str) -> String | f:src/auth.rs:1-3")),
        "{}",
        out.content
    );
    let hidden = f.run(json!({"op": "find", "query": "helper"})).await;
    assert!(
        hidden.content.contains("| symbol | - | fn helper() | f:src/auth.rs:"),
        "an unexported symbol has the same row: {}",
        hidden.content
    );
}

#[tokio::test]
async fn code_find_limit_defaults_to_20_and_stops_at_100() {
    let f = fixture();
    let mut src = String::new();
    for i in 0..130 {
        src.push_str(&format!("pub fn bulk_{i}() {{}}\n"));
    }
    f.env.write("src/bulk.rs", &src);
    f.index.rebuild().unwrap();
    let lines = |o: &teff_core::tool::ToolOutput| o.content.lines().count();
    assert_eq!(
        lines(&f.run(json!({"op": "find", "query": "bulk"})).await),
        20
    );
    assert_eq!(
        lines(
            &f.run(json!({"op": "find", "query": "bulk", "limit": 5}))
                .await
        ),
        5
    );
    assert_eq!(
        lines(
            &f.run(json!({"op": "find", "query": "bulk", "limit": 5000}))
                .await
        ),
        100
    );
}

#[tokio::test]
async fn code_show_prints_the_exact_numbered_source() {
    let f = fixture();
    let out = f.run(json!({"op": "show", "id": f.id("sign")})).await;
    assert_eq!(out.status, ToolStatus::Ok);
    let (head, source) = out.content.split_once('\n').unwrap();
    let id = f.id("sign");
    assert!(head.starts_with(&format!("{id} | symbol | - | pub fn sign(t: &str) -> String | f:src/auth.rs:5-7")), "{head}");
    assert_eq!(source, "5\tpub fn sign(t: &str) -> String {\n6\t    format!(\"{t}\")\n7\t}");
}

#[tokio::test]
async fn code_unknown_id_fails_and_points_at_find() {
    let f = fixture();
    for op in ["show", "callers", "callees"] {
        let out = f.run(json!({"op": op, "id": "nosuchid"})).await;
        assert_eq!(out.status, ToolStatus::Failed, "{op}");
        assert_eq!(out.content, "unknown symbol id nosuchid; use code find");
    }
}

#[tokio::test]
async fn code_callers_and_callees_end_with_the_lower_bound_note() {
    let f = fixture();
    let note = "[lower bound: calls through strings, unknown receivers and most cross-file calls are not seen]";
    let callers = f.run(json!({"op": "callers", "id": f.id("rotate")})).await;
    assert_eq!(callers.status, ToolStatus::Ok);
    let lines: Vec<&str> = callers.content.lines().collect();
    assert_eq!(lines.len(), 2, "{}", callers.content);
    assert!(
        lines[0].contains("| symbol | - | fn helper() | f:src/auth.rs:9-11"),
        "{}",
        lines[0]
    );
    assert_eq!(lines[1], note);

    let callees = f.run(json!({"op": "callees", "id": f.id("rotate")})).await;
    let lines: Vec<&str> = callees.content.lines().collect();
    assert!(
        lines[0].contains("pub fn sign(t: &str) -> String"),
        "{}",
        callees.content
    );
    assert_eq!(*lines.last().unwrap(), note);
}

#[tokio::test]
async fn code_empty_results_are_ok_with_no_symbols() {
    let f = fixture();
    let found = f.run(json!({"op": "find", "query": "zzzzzz"})).await;
    assert_eq!(
        (found.status, found.content.as_str()),
        (ToolStatus::Ok, "no symbols")
    );
    let callers = f.run(json!({"op": "callers", "id": f.id("helper")})).await;
    assert_eq!(
        (callers.status, callers.content.as_str()),
        (ToolStatus::Ok, "no symbols")
    );
    let map = f.run(json!({"op": "map", "path": "notes.txt"})).await;
    assert_eq!(
        (map.status, map.content.as_str()),
        (ToolStatus::Ok, "no symbols")
    );
}

#[tokio::test]
async fn code_without_an_index_fails_cleanly() {
    let f = fixture();
    let out = run(&f.code, json!({"op": "map"}), &f.env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert_eq!(out.content, "code index unavailable");
}

#[tokio::test]
async fn code_rejects_bad_arguments() {
    let f = fixture();
    let cases = [
        (json!({}), "missing `op`"),
        (json!({"op": "delete"}), "unknown op `delete`"),
        (json!({"op": "find"}), "find needs `query`"),
        (json!({"op": "show"}), "missing `id`"),
        (
            json!({"op": "map", "budget": "lots"}),
            "`budget` must be a non-negative integer",
        ),
    ];
    for (input, want) in cases {
        let out = f.run(input.clone()).await;
        assert_eq!(out.status, ToolStatus::Failed, "{input}");
        assert!(out.content.starts_with(want), "{input}: {}", out.content);
    }
}

#[tokio::test]
async fn code_is_a_read_only_tool_with_a_read_action_and_a_target() {
    let f = fixture();
    assert_eq!(f.code.def().name, "code");
    assert!(f.code.def().read_only);
    let cx = f.cx("c1");
    let whole = f
        .code
        .actions(&json!({"op": "find", "query": "rotate"}), &cx)
        .unwrap();
    assert_eq!(whole.len(), 1);
    assert_eq!(whole[0].kind, ActionKind::Read);
    assert_eq!(whole[0].paths, std::slice::from_ref(&f.env.root));
    let scoped = f
        .code
        .actions(&json!({"op": "map", "path": "src"}), &cx)
        .unwrap();
    assert_eq!(scoped[0].paths, [f.env.root.join("src")]);
    assert_eq!(
        f.code.target(&json!({"op": "find", "query": "rotate"})),
        "find rotate"
    );
    assert_eq!(
        f.code.target(&json!({"op": "map", "path": "src"})),
        "map src"
    );
    assert_eq!(
        f.code.target(&json!({"op": "show", "id": "abc123"})),
        "show abc123"
    );
}

#[tokio::test]
async fn code_is_given_to_every_agent() {
    let f = fixture();
    for agent in [
        session_agent(),
        subagent(teff_core::protocol::Role::Reviewer, false),
    ] {
        assert_eq!(names(&f.provider.tools(&agent)), ["code"]);
    }
}

/// `sot:NAME rest` keeps only files under `src/web/`.
struct WebOnly;

impl SearchFilter for WebOnly {
    #[allow(clippy::type_complexity)]
    fn take(&self, pattern: &str) -> Option<(String, Arc<dyn Fn(&str) -> bool + Send + Sync>)> {
        let rest = pattern.strip_prefix("sot:WEB")?;
        Some((
            rest.trim().to_string(),
            Arc::new(|file: &str| file.starts_with("src/web/")),
        ))
    }
}

#[tokio::test]
async fn code_find_and_map_apply_a_registered_filter() {
    let f = fixture();
    // The filter lives on `BuiltinTools`, as `sot:` registers it; the `code` tool was built
    // before it was added and sees it all the same.
    f.builtin.search_filter(Arc::new(WebOnly));
    let found = f.run(json!({"op": "find", "query": "sot:WEB r"})).await;
    assert!(
        found.content.contains("fn render()") && !found.content.contains("rotate"),
        "{}",
        found.content
    );
    let none = f
        .run(json!({"op": "find", "query": "sot:WEB rotate"}))
        .await;
    assert_eq!(none.content, "no symbols");

    let map = f.run(json!({"op": "map", "path": "sot:WEB"})).await;
    assert!(
        map.content.contains("src/web/page.rs") && !map.content.contains("src/auth.rs"),
        "{}",
        map.content
    );
    assert!(map.content.contains("[1 of 1 symbols, "), "{}", map.content);
    let unfiltered = f.run(json!({"op": "map"})).await;
    assert!(unfiltered.content.contains("src/auth.rs"));

    let action = f
        .code
        .actions(&json!({"op": "map", "path": "sot:WEB"}), &f.cx("c1"))
        .unwrap();
    assert_eq!(
        action[0].paths,
        std::slice::from_ref(&f.env.root),
        "a filter prefix is not a folder"
    );
}
