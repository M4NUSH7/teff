use crate::tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::protocol::ToolStatus;
use teff_core::tokens;
use teff_core::tool::{ActionKind, Method, Tool, ToolCx, ToolOutput, ToolProvider, half_size_ok};
use tools_common::*;

const SOURCES: [(&str, &str); 3] = [
    (
        "src/auth.rs",
        include_str!("../fixtures/code_pattern/src/auth.rs"),
    ),
    (
        "src/handler.py",
        include_str!("../fixtures/code_pattern/src/handler.py"),
    ),
    (
        "src/web.ts",
        include_str!("../fixtures/code_pattern/src/web.ts"),
    ),
];
const GOLDEN: &str = include_str!("../fixtures/code_pattern/golden.txt");
const RULE: &str = r#"
id = "selected-calls"
language = ["rust", "typescript", "python"]
severity = "warning"
message = "call with $T"
[rule]
any = [{ pattern = "verify($T)" }, { pattern = "skip($T)" }]
not = { pattern = "verify(user.id)" }
"#;

struct Fixture {
    env: Env,
    code: Arc<dyn Tool>,
    index: Option<Arc<CodeIndex>>,
}

fn fixture(indexed: bool) -> Fixture {
    let env = Env::new();
    for (path, text) in SOURCES {
        env.write(path, text);
    }
    let index = indexed.then(|| {
        let index = Arc::new(CodeIndex::open(env.code_db(), env.root.clone()).unwrap());
        index.rebuild().unwrap();
        index
    });
    let code = CodeTools::new(None).tools(&session_agent()).remove(0);
    Fixture { env, code, index }
}

impl Fixture {
    fn cx(&self) -> ToolCx {
        let mut cx = self.env.cx("pattern");
        cx.index = self.index.clone();
        cx
    }

    async fn run(&self, input: Value) -> ToolOutput {
        run(&self.code, input, &self.cx()).await
    }

    fn hashes(&self) -> Vec<Vec<u8>> {
        SOURCES
            .iter()
            .map(|(p, _)| Sha256::digest(std::fs::read(self.env.root.join(p)).unwrap()).to_vec())
            .collect()
    }
}

fn golden(n: usize) -> String {
    GOLDEN
        .replace("\r\n", "\n")
        .trim_end()
        .split("\n---\n")
        .nth(n)
        .unwrap()
        .to_owned()
}

fn match_lines(text: &str) -> usize {
    text.lines()
        .filter(|line| line.starts_with("  ") && !line.starts_with("  ->"))
        .count()
}

#[tokio::test]
async fn pattern_calls_in_three_languages_match_the_golden() {
    let f = fixture(false);
    for (n, lang) in ["rust", "python", "typescript"].iter().enumerate() {
        let out = f
            .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": lang}))
            .await;
        assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
        assert_eq!(out.content, golden(n));
    }
}

#[tokio::test]
async fn pattern_infers_file_language_and_validates_arguments() {
    let f = fixture(false);
    let out = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/auth.rs"}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, golden(0));
    for input in [
        json!({"op": "pattern", "pattern": "verify($T)", "path": "src"}),
        json!({"op": "pattern", "pattern": "verify($T)"}),
    ] {
        let out = f.run(input).await;
        assert_eq!(out.status, ToolStatus::Failed);
        assert_eq!(
            out.content,
            "pattern needs `lang` when path is a folder or absent"
        );
    }
    for input in [
        json!({"op": "pattern", "lang": "rust"}),
        json!({"op": "pattern", "pattern": "verify($T)", "rule": RULE, "lang": "rust"}),
    ] {
        let out = f.run(input).await;
        assert_eq!(out.status, ToolStatus::Failed);
        assert_eq!(out.content, "pattern needs `pattern` or `rule`");
    }
    let bad_lang = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": "unknown"}))
        .await;
    assert_eq!(bad_lang.status, ToolStatus::Failed);
    assert_eq!(bad_lang.content, "unknown language unknown");
}

#[tokio::test]
async fn toml_any_and_not_search_the_declared_languages() {
    let f = fixture(false);
    let out = f.run(json!({"op": "pattern", "rule": RULE})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.content, golden(3));
    let scoped = f
        .run(json!({"op": "pattern", "rule": RULE, "lang": "python", "path": "src"}))
        .await;
    assert_eq!(match_lines(&scoped.content), 2);
    assert!(scoped.content.starts_with("src/handler.py (2)\n"));
    assert!(!scoped.content.contains("src/auth.rs"));
    assert!(!scoped.content.contains("src/web.ts"));
    let bad = f
        .run(json!({"op": "pattern", "rule": "not valid TOML"}))
        .await;
    assert_eq!(bad.status, ToolStatus::Failed);
    assert!(bad.content.starts_with("bad rule:"));
}

#[tokio::test]
async fn budget_and_limit_bound_output_and_keep_the_total() {
    let f = fixture(false);
    f.env.write(
        "src/bulk.rs",
        &format!("fn bulk() {{\n{}}}\n", "    verify(token);\n".repeat(200)),
    );
    let out = f.run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/bulk.rs", "budget": 100, "limit": 100})).await;
    assert_eq!(out.status, ToolStatus::Ok);
    let (body, trailer) = out.content.rsplit_once('\n').unwrap();
    assert!(tokens::count(body) <= 100, "{}", out.content);
    assert!(trailer.contains("of 200 matches in 1 files; narrow with path or raise limit]"));
    let limited = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/bulk.rs", "limit": 3}))
        .await;
    assert_eq!(match_lines(&limited.content), 3);
    assert!(
        limited
            .content
            .ends_with("[3 of 200 matches in 1 files; narrow with path or raise limit]")
    );
    let default_limit = f.run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/bulk.rs", "budget": 8000})).await;
    assert_eq!(match_lines(&default_limit.content), 20);
    let clamped = f.run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/bulk.rs", "limit": 1000, "budget": 100000})).await;
    assert_eq!(match_lines(&clamped.content), 100);
    let minimum = f.run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/bulk.rs", "limit": 0, "budget": 0})).await;
    assert_eq!(match_lines(&minimum.content), 1);
    f.env.write(
        "src/bulk.rs",
        &format!("fn bulk() {{\n{}}}\n", "    verify(token);\n".repeat(1_001)),
    );
    let saturated = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/bulk.rs"}))
        .await;
    assert!(saturated.content.contains("of 1000+ matches"));
}

#[tokio::test]
async fn fix_is_only_a_preview_and_capture_lists_are_bounded() {
    let f = fixture(false);
    let before = f.hashes();
    let out = f
        .run(
            json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust", "fix": "checked($T)"}),
        )
        .await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(out.content.contains("\n  -> checked(token)\n"));
    assert!(out.content.contains("\n  -> checked(user.id)\n"));
    let multi = f.run(json!({"op": "pattern", "pattern": "verify_with($T, $$$A)", "lang": "rust", "fix": "checked($T, $$$A)"})).await;
    assert_eq!(multi.status, ToolStatus::Ok, "{}", multi.content);
    assert!(
        multi
            .content
            .contains("A=[opts, cb, one, two, three, ...]  T=token")
    );
    assert!(
        multi
            .content
            .contains("  -> checked(token, opts, cb, one, two, three, four)")
    );
    let rule_fix = format!("fix = 'checked($T)'\n{RULE}");
    let ruled = f
        .run(json!({"op": "pattern", "rule": rule_fix, "lang": "python"}))
        .await;
    assert_eq!(ruled.status, ToolStatus::Ok, "{}", ruled.content);
    assert_eq!(ruled.content.matches("  -> checked(token)").count(), 2);
    assert_eq!(f.hashes(), before);
    for out in [&out, &multi, &ruled] {
        assert!(out.touched.is_empty());
        assert!(out.diffs.is_empty());
    }
    assert!(f.code.def().read_only);
    let actions = f
        .code
        .actions(
            &json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust"}),
            &f.cx(),
        )
        .unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, ActionKind::Read);
    assert_eq!(actions[0].paths, std::slice::from_ref(&f.env.root));
}

#[tokio::test]
async fn pattern_without_an_index_works_and_indexed_matches_show_symbols() {
    let f = fixture(false);
    let out = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust"}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, golden(0));
    let find = f.run(json!({"op": "find", "query": "rotate"})).await;
    assert_eq!(find.status, ToolStatus::Failed);
    assert_eq!(find.content, "code index unavailable");
    let f = fixture(true);
    let out = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust"}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert!(
        out.content
            .contains("  2  pub fn rotate(token: &str)  verify(token)  T=token"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn no_matches_bad_patterns_and_skipped_files_have_clear_results() {
    let f = fixture(false);
    let out = f
        .run(json!({"op": "pattern", "pattern": "absent($T)", "lang": "rust"}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, "no matches in 1 files scanned");
    let bad_src = "verify( { [";
    let bad = f
        .run(json!({"op": "pattern", "pattern": bad_src, "lang": "rust"}))
        .await;
    assert_eq!(bad.status, ToolStatus::Failed);
    assert!(bad.content.starts_with("bad pattern: "));
    assert!(bad.content.contains(bad_src));
    f.env.write("src/huge.rs", &" ".repeat(2 * 1024 * 1024));
    f.env.write("src/broken.rs", "fn broken( {");
    let skipped = f
        .run(json!({"op": "pattern", "pattern": "absent($T)", "lang": "rust"}))
        .await;
    assert_eq!(skipped.status, ToolStatus::Ok);
    assert_eq!(skipped.content, "no matches in 1 files scanned; 2 skipped");
    let found = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust"}))
        .await;
    assert!(
        found
            .content
            .ends_with("[2 of 2 matches in 1 files; 2 skipped]")
    );
}

#[tokio::test]
async fn compression_accounts_for_the_raw_search_alternative() {
    let f = fixture(false);
    let call = format!(
        "    verify(\n        {}\n    );\n",
        "long_argument_".repeat(30)
    );
    f.env.write(
        "src/large.rs",
        &format!("fn bulk() {{\n{}}}\n", call.repeat(40)),
    );
    let out = f.run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/large.rs", "limit": 100, "budget": 8000})).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(match_lines(&out.content), 40);
    let cx = f.cx();
    let mut harness = cx.harness();
    harness.cut = false;
    cx.harness.set(harness);
    let off = tokio::time::timeout(std::time::Duration::from_secs(10), run(&f.code, json!({"op":"pattern","pattern":"verify($T)","path":"src/large.rs","limit":100,"budget":8000}), &cx)).await.unwrap();
    assert_eq!(off.content, out.content);
    assert!(off.compression.is_none());
    let compression = out.compression.unwrap();
    assert_eq!(compression.method, Method::Collapsed);
    assert_eq!(compression.bytes_after, out.content.len() as u64);
    let matched = format!("verify(\n        {}\n    )", "long_argument_".repeat(30));
    let expected_raw: usize = (0..40)
        .map(|n| format!("src/large.rs:{}: {matched}\n", 2 + n * 3).len())
        .sum();
    assert_eq!(compression.bytes_before, expected_raw as u64);
    assert!(half_size_ok(expected_raw, out.content.len()));
    assert!(compression.bytes_after < compression.bytes_before);
    assert!(compression.blob.is_none());
    f.env.write("src/single.rs", "fn single() { verify(x); }\n");
    let single = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "path": "src/single.rs"}))
        .await;
    assert_eq!(single.status, ToolStatus::Ok);
    assert!(single.compression.is_none());
    assert_eq!(match_lines(&single.content), 1);
}

#[tokio::test]
async fn already_cancelled_search_returns_a_cancelled_result() {
    let f = fixture(false);
    f.env.cancel.send_replace(true);
    let out = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust"}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, "no matches in 0 files scanned; cancelled");
}

#[tokio::test]
async fn schema_adds_pattern_and_preserves_the_existing_operations() {
    let f = fixture(true);
    let def = f.code.def();
    assert!(def.read_only);
    assert_eq!(
        def.schema["properties"]["op"]["enum"],
        json!(["map", "find", "show", "callers", "callees", "pattern", "path", "affected", "explain", "file", "query", "hubs", "history", "diff"])
    );
    assert_eq!(def.schema["required"], json!(["op"]));
    for key in [
        "pattern", "rule", "lang", "path", "limit", "budget", "fix", "query", "id",
    ] {
        assert!(def.schema["properties"].get(key).is_some(), "{key}");
    }
    assert!(def.description.starts_with("Query the code index with one operation: map, find, show, callers, callees or pattern."));
    assert_eq!(
        def.schema["properties"]["pattern"]["description"],
        json!("pattern: code with $X, $$$X and $_; exclusive with rule")
    );
    let map = f.run(json!({"op": "map"})).await;
    assert_eq!(map.status, ToolStatus::Ok);
    let find = f.run(json!({"op": "find", "query": "rotate"})).await;
    assert_eq!(find.status, ToolStatus::Ok);
    let id = f.index.as_ref().unwrap().find("rotate", 1).unwrap()[0]
        .id
        .0
        .clone();
    for op in ["show", "callers", "callees"] {
        let out = f.run(json!({"op": op, "id": id})).await;
        assert_eq!(out.status, ToolStatus::Ok, "{op}: {}", out.content);
    }
}

#[tokio::test]
async fn walker_ignores_generated_files_and_scopes_folder_searches() {
    let f = fixture(false);
    f.env.write("vendor/copy.rs", SOURCES[0].1);
    f.env.write("target/copy.rs", SOURCES[0].1);
    f.env.write("src/ignored.rs", SOURCES[0].1);
    f.env.write(".teffignore", "src/ignored.rs\n");
    f.env.write("outside.rs", SOURCES[0].1);
    let out = f
        .run(json!({"op": "pattern", "pattern": "verify($T)", "lang": "rust", "path": "src"}))
        .await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, golden(0));
}
