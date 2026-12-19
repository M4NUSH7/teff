//! Typed symbol ids: `sym:` before every printed id behind `index.typed_ids`, both forms accepted as input, stored ids untouched.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::{CodeTools, collapse, shape_file};
use teff_core::index::{CodeIndex, SymbolId, shown, strip};
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::Hit;
use tools_common::*;

const AUTH: &str = "pub fn rotate(token: &str) -> String {\n    sign(token)\n}\n\npub fn sign(t: &str) -> String {\n    format!(\"{t}\")\n}\n\nfn helper() {\n    rotate(\"x\");\n}\n";
const LIB: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

/// The id the previous release stored for `add` in `src/lib.rs` (pinned by `index_ids`).
const ADD_ID: &str = "nt5vg7eq";

const LOWER_BOUND: &str = "[lower bound: calls through strings, unknown receivers and most cross-file calls are not seen]";

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<dyn Tool>,
}

fn fixture(typed: bool) -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", AUTH);
    env.write("src/lib.rs", LIB);
    let index = Arc::new(CodeIndex::open(env.code_db(), env.root.clone()).unwrap());
    index.set_typed_ids(typed);
    index.rebuild().unwrap();
    let code = CodeTools::new(None).tools(&session_agent()).remove(0);
    Fixture { env, index, code }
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

    /// The stored (bare) id of the symbol called `name`.
    fn id(&self, name: &str) -> String {
        self.index.find(name, 1).unwrap()[0].id.0.clone()
    }

    fn ids(&self) -> HashSet<String> {
        self.index.find("fn", 100).unwrap().into_iter().map(|s| s.id.0).collect()
    }
}

/// `sym:` and eight characters of `a-z2-7` (the pattern 47-01 parses).
fn is_typed_id(text: &str) -> bool {
    text.strip_prefix("sym:").is_some_and(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)))
}

/// `text` with every `sym:<id>` removed still holds no bare id of `ids`.
fn no_bare_id(text: &str, ids: &HashSet<String>) -> bool {
    ids.iter().all(|id| !text.replace(&format!("sym:{id}"), "").contains(id.as_str()))
}

#[test]
fn shown_adds_the_prefix_when_typed() {
    let id = SymbolId("abcd2345".to_string());
    assert_eq!(shown(&id, true), "sym:abcd2345");
    assert_eq!(shown(&id, false), "abcd2345");
}

#[tokio::test]
async fn find_prints_prefixed_ids() {
    let f = fixture(true);
    assert!(f.index.typed_ids());
    let out = f.run(json!({"op": "find", "query": "fn"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let lines: Vec<&str> = out.content.lines().collect();
    assert_eq!(lines.len(), 4, "{}", out.content);
    let ids = f.ids();
    for line in lines {
        let first = line.split_whitespace().next().unwrap_or_default();
        assert!(is_typed_id(first), "no prefix on `{line}`");
        assert!(ids.contains(strip(first)), "`{line}` is not a stored id");
    }
    assert!(no_bare_id(&out.content, &ids), "{}", out.content);
}

#[tokio::test]
async fn show_callers_callees_print_prefixed() {
    let f = fixture(true);
    let (rotate, sign, helper) = (f.id("rotate"), f.id("sign"), f.id("helper"));

    let callers = f.run(json!({"op": "callers", "id": rotate})).await;
    assert_eq!(callers.status, ToolStatus::Ok, "{}", callers.content);
    assert!(callers.content.starts_with(&format!("sym:{helper} | symbol | ")), "{}", callers.content);
    assert!(callers.content.ends_with(LOWER_BOUND), "{}", callers.content);

    let callees = f.run(json!({"op": "callees", "id": rotate})).await;
    assert_eq!(callees.status, ToolStatus::Ok, "{}", callees.content);
    assert!(callees.content.starts_with(&format!("sym:{sign} | symbol | ")), "{}", callees.content);
    assert!(callees.content.ends_with(LOWER_BOUND), "{}", callees.content);

    // `show` prints the source and its place: whatever id it prints carries the prefix.
    let show = f.run(json!({"op": "show", "id": sign})).await;
    assert_eq!(show.status, ToolStatus::Ok, "{}", show.content);
    let (head, source) = show.content.split_once('\n').unwrap();
    assert!(head.starts_with(&format!("sym:{sign} | symbol | ")) && head.contains("| f:src/auth.rs:5-7"), "{head}");
    assert!(source.starts_with("5\tpub fn sign"), "{source}");
    assert!(no_bare_id(&show.content, &f.ids()), "{}", show.content);
}

#[tokio::test]
async fn collapse_and_outline_print_prefixed() {
    let f = fixture(true);
    let (rotate, sign, helper) = (f.id("rotate"), f.id("sign"), f.id("helper"));
    let hits: Vec<Hit> = [1u32, 2, 5, 6, 9, 10]
        .iter()
        .map(|line| Hit { path: "src/auth.rs".into(), line: *line, text: "x".into() })
        .collect();
    let collapsed = collapse(&hits, &f.index).expect("six hits inside three symbols collapse");
    for id in [&rotate, &sign, &helper] {
        assert!(collapsed.contains(&format!("  sym:{id}  ")), "{collapsed}");
    }
    assert!(no_bare_id(&collapsed, &f.ids()), "{collapsed}");

    let big: String = (0..205).map(|i| format!("pub fn step_{i}() {{}}\n")).collect();
    let path = f.env.write("src/big.rs", &big);
    f.index.rebuild().unwrap();
    let outline = shape_file(&f.index, "src/big.rs", &std::fs::read_to_string(path).unwrap()).expect("a 205-line indexed file has an outline");
    let symbols = f.index.file_symbols("src/big.rs").unwrap();
    assert_eq!(outline.lines().count(), 1 + symbols.len(), "a header and one line per symbol");
    let bare: HashSet<String> = symbols.iter().map(|s| s.id.0.clone()).collect();
    for line in outline.lines().skip(1) {
        let first = line.split_whitespace().next().unwrap_or_default();
        assert!(is_typed_id(first), "no prefix on `{line}`");
        assert!(bare.contains(strip(first)), "`{line}` is not a stored id");
    }
}

#[tokio::test]
async fn strip_accepts_both_forms() {
    assert_eq!(strip("sym:abcd2345"), "abcd2345");
    assert_eq!(strip("abcd2345"), "abcd2345");
    for typed in [false, true] {
        let f = fixture(typed);
        let id = f.id("rotate");
        for op in ["show", "callers", "callees"] {
            let bare = f.run(json!({"op": op, "id": id})).await;
            let prefixed = f.run(json!({"op": op, "id": format!("sym:{id}")})).await;
            assert_eq!(bare.status, ToolStatus::Ok, "{op} typed={typed}: {}", bare.content);
            assert_eq!(prefixed.status, ToolStatus::Ok, "{op} typed={typed}: {}", prefixed.content);
            assert_eq!(prefixed.content, bare.content, "{op} typed={typed}");
        }
    }
}

#[tokio::test]
async fn capital_prefix_is_not_a_prefix() {
    assert_eq!(strip("SYM:abcd2345"), "SYM:abcd2345");
    let f = fixture(true);
    let id = f.id("rotate");
    for op in ["show", "callers", "callees"] {
        let out = f.run(json!({"op": op, "id": format!("SYM:{id}")})).await;
        assert_eq!(out.status, ToolStatus::Failed, "{op}: {}", out.content);
        assert!(out.content.contains(&format!("SYM:{id}")), "the message echoes what was asked: {}", out.content);
    }
    let missing = f.run(json!({"op": "show", "id": "sym:zzzzzzzz"})).await;
    assert_eq!(missing.status, ToolStatus::Failed, "{}", missing.content);
    assert!(missing.content.contains("sym:zzzzzzzz"), "the message echoes what was asked: {}", missing.content);
}

#[test]
fn stored_ids_unchanged() {
    let f = fixture(true);
    let stored: Vec<(String, String)> = f
        .env
        .code_db()
        .read(|c| {
            let mut stmt = c.prepare("SELECT file, id FROM symbols ORDER BY file, id")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    let lib: Vec<&str> = stored.iter().filter(|(file, _)| file == "src/lib.rs").map(|(_, id)| id.as_str()).collect();
    assert_eq!(lib, [ADD_ID], "the stored id of `add`");
    assert_eq!(stored.len(), 4);
    for (_, id) in &stored {
        assert!(id.len() == 8 && id.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)), "stored id `{id}` carries no prefix");
    }
}

#[tokio::test]
async fn printed_id_matches_47_pattern() {
    let f = fixture(true);
    let out = f.run(json!({"op": "find", "query": "add"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let first = out.content.split_whitespace().next().unwrap_or_default();
    assert!(is_typed_id(first), "`{first}` in {}", out.content);
    assert_eq!(first, format!("sym:{ADD_ID}"));
}

#[tokio::test]
async fn off_equals_previous_output() {
    let f = fixture(false);
    assert!(!f.index.typed_ids());
    let found = f.run(json!({"op": "find", "query": "add"})).await;
    let row = |id: &str, signature: &str, at: &str| format!("{id} | symbol | - | {signature} | f:{at}");
    assert!(found.content.starts_with(&row(ADD_ID, "pub fn add(a: i32, b: i32) -> i32", "src/lib.rs:1-3")), "{}", found.content);
    assert_eq!(found.content.lines().count(), 1, "{}", found.content);
    let shown_text = f.run(json!({"op": "show", "id": ADD_ID})).await;
    let (head, source) = shown_text.content.split_once('\n').unwrap();
    assert!(head.starts_with(&row(ADD_ID, "pub fn add(a: i32, b: i32) -> i32", "src/lib.rs:1-3")), "{head}");
    assert_eq!(source, "1\tpub fn add(a: i32, b: i32) -> i32 {\n2\t    a + b\n3\t}");
    assert_eq!(f.run(json!({"op": "callers", "id": ADD_ID})).await.content, "no symbols");
    assert_eq!(f.run(json!({"op": "callees", "id": ADD_ID})).await.content, "no symbols");

    let (rotate, sign, helper) = (f.id("rotate"), f.id("sign"), f.id("helper"));
    let rotated = f.run(json!({"op": "find", "query": "rotate"})).await;
    assert!(rotated.content.starts_with(&row(&rotate, "pub fn rotate(token: &str) -> String", "src/auth.rs:1-3")), "{}", rotated.content);
    let callers = f.run(json!({"op": "callers", "id": rotate})).await;
    assert!(callers.content.starts_with(&row(&helper, "fn helper()", "src/auth.rs:9-11")), "{}", callers.content);
    assert!(callers.content.ends_with(&format!("\n{LOWER_BOUND}")) && callers.content.lines().count() == 2, "{}", callers.content);
    let callees = f.run(json!({"op": "callees", "id": rotate})).await;
    assert!(callees.content.starts_with(&row(&sign, "pub fn sign(t: &str) -> String", "src/auth.rs:5-7")), "{}", callees.content);
    assert!(!callees.content.contains("sym:"), "{}", callees.content);
}

#[tokio::test]
async fn map_prints_prefixed_ids() {
    let f = fixture(true);
    let out = f.run(json!({"op": "map"})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let rows: Vec<&str> = out.content.lines().filter(|l| l.starts_with("  ")).collect();
    assert!(!rows.is_empty(), "{}", out.content);
    for row in rows {
        let first = row.split_whitespace().next().unwrap_or_default();
        assert!(is_typed_id(first), "no prefix on `{row}`");
    }
    assert!(no_bare_id(&out.content, &f.ids()), "{}", out.content);
}
