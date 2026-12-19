//! Where every SOT tag stands is kept with the code index and read through `code`.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use teff_core::code_tool::CodeTools;
use teff_core::index::{CodeIndex, tags};
use teff_core::sot::{tagged_files, tags_in};
use teff_core::tool::ToolProvider;
use teff_store::{Db, StoreKind, StorePaths};
use tools_common::{Env, run, session_agent};

/// The index of `root` with its code file at the project's own place.
fn index_of(root: &Path) -> (Arc<CodeIndex>, Arc<Db>) {
    let paths = StorePaths::at(root.join(".teff").join("state"));
    let code = Arc::new(Db::open_as(&paths.code_db(), StoreKind::Code).unwrap());
    let index = Arc::new(CodeIndex::open(code.clone(), root.to_path_buf()).unwrap());
    (index, code)
}

/// `(path, line, tag)` of every row of the table.
fn positions(code: &Db) -> Vec<(String, u32, String)> {
    code.read(|c| {
        let mut stmt = c.prepare("SELECT path, line, tag FROM tags ORDER BY path, line, tag")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

fn row(path: &str, line: u32, tag: &str) -> (String, u32, String) {
    (path.to_string(), line, tag.to_string())
}

#[test]
fn scan_finds_tags_with_lines() {
    let text = "fn a() {}\n// [SOT:store] in a comment\nfn b() {}\nlet s = \"[SOT:cache]\";\n// [SOT:auth] and [SOT:not-a-name]\n";
    let want = vec![(2, "store".to_string()), (4, "cache".to_string()), (5, "auth".to_string())];
    assert_eq!(tags::scan(text), want);
    assert_eq!(tags::scan(text), tags_in(text), "the rule the write check applies");
}

#[test]
fn positions_follow_an_edit() {
    let env = Env::new();
    env.write("src/a.rs", "// [SOT:store] here\npub fn a() {}\n");
    let (index, code) = index_of(&env.root);
    index.ensure().unwrap();
    assert_eq!(positions(&code), vec![row("src/a.rs", 1, "store")]);
    let moved = format!("{}// [SOT:store] here\npub fn a() {{}}\n", "// filler\n".repeat(10));
    env.write("src/a.rs", &moved);
    index.ensure().unwrap();
    assert_eq!(positions(&code), vec![row("src/a.rs", 11, "store")], "one row, at the new line");
}

#[test]
fn a_tag_gives_a_tagged_edge() {
    let env = Env::new();
    env.write("src/a.rs", "// [SOT:outer] the file\n\npub fn holder() {\n    // [SOT:inner] here\n}\n");
    let (index, code) = index_of(&env.root);
    index.ensure().unwrap();
    let holder = index.find("holder", 1).unwrap()[0].id.0.clone();
    let edges: Vec<(String, String, String)> = code
        .read(|c| {
            let mut stmt = c.prepare("SELECT caller, callee, origin FROM edges WHERE rel = 'tagged' ORDER BY callee")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    let edge = |src: &str, dst: &str| (src.to_string(), dst.to_string(), "extracted".to_string());
    assert_eq!(edges, vec![edge(&holder, "tag:inner"), edge("f:src/a.rs", "tag:outer")]);
}

#[test]
fn counts_read_the_table() {
    let env = Env::new();
    env.write("src/a.rs", "// [SOT:store] a\npub fn a() {}\n");
    env.write("src/b.py", "# [SOT:store] b\n# [SOT:cache] b\ndef b():\n    pass\n");
    let walked = tagged_files(&env.root);
    let want: BTreeMap<String, Vec<String>> = [
        ("cache".to_string(), vec!["src/b.py".to_string()]),
        ("store".to_string(), vec!["src/a.rs".to_string(), "src/b.py".to_string()]),
    ]
    .into();
    assert_eq!(walked, want);
    let (index, code) = index_of(&env.root);
    index.ensure().unwrap();
    assert!(!positions(&code).is_empty(), "the table is filled");
    assert_eq!(tagged_files(&env.root), want, "the table says what the walk said");
    env.write("src/a.rs", "// [SOT:store] a\n// [SOT:late] not indexed yet\npub fn a() {}\n");
    assert_eq!(tagged_files(&env.root), want, "an indexed project is not walked again");
}

#[tokio::test]
async fn find_by_tag() {
    let env = Env::new();
    let body = format!("{}// [SOT:store_locate] the one place\npub fn locate() {{}}\n", "// filler\n".repeat(11));
    env.write("src/a.rs", &body);
    env.write("src/b.rs", "pub fn other() {}\n");
    let (index, _) = index_of(&env.root);
    index.ensure().unwrap();
    let tool = CodeTools::new(Some(Arc::new(env.provider(env.no_rtk(), &[])))).tools(&session_agent()).remove(0);
    let mut cx = env.cx("c1");
    cx.index = Some(index);
    let out = run(&tool, json!({"op": "find", "query": "tag:store_locate"}), &cx).await.content;
    assert!(out.contains("src/a.rs") && out.contains("12"), "file and line:\n{out}");
    assert!(!out.contains("src/b.rs"), "{out}");
}

/// Every file under `root` but the state folder, as project-relative paths.
fn files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if rel == ".teff/state" {
            continue;
        }
        if path.is_dir() {
            files(root, &path, out);
        } else {
            out.push(rel);
        }
    }
}

#[test]
fn no_index_file_in_the_project() {
    let env = Env::new();
    env.write("src/a.rs", "// [SOT:store] a\npub fn a() {}\n");
    let listing = || {
        let mut out = Vec::new();
        files(&env.root, &env.root, &mut out);
        out.sort();
        out
    };
    let before = listing();
    let (index, code) = index_of(&env.root);
    index.rebuild().unwrap();
    assert_eq!(positions(&code), vec![row("src/a.rs", 1, "store")], "the positions are kept in the store");
    assert_eq!(listing(), before, "nothing is written into the project");
}
