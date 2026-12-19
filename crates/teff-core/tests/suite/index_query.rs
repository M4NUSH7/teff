use std::sync::Arc;

use teff_core::index::{CodeIndex, SymbolKind, open_code};
use teff_store::{Db, StorePaths};

fn index_files(files: &[(&str, &str)]) -> (tempfile::TempDir, CodeIndex) {
    let dir = tempfile::tempdir().unwrap();
    for (path, src) in files {
        let p = dir.path().join(path);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, src).unwrap();
    }
    let db = open_code(&StorePaths::at(dir.path())).unwrap().db;
    let idx = CodeIndex::open(db, dir.path().to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    (dir, idx)
}

#[test]
fn index_parse_failure_is_isolated() {
    let (_dir, idx) = index_files(&[
        ("src/ok.rs", "pub fn ok() {}\n"),
        ("src/bad.rs", "fn unclosed(\n"),
    ]);
    let report = idx.rebuild().unwrap();
    assert_eq!(report.files_failed, 1);
    assert!(report.files_indexed >= 1);
    assert!(
        idx.file_symbols("src/ok.rs")
            .unwrap()
            .iter()
            .any(|s| s.name == "ok")
    );
    assert!(idx.file_symbols("src/bad.rs").unwrap().is_empty());
    assert!(!idx.is_indexed("src/bad.rs").unwrap());
    let errors: i64 = idx
        .dump()
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("F\t") && l.contains("bad.rs"))
        .count() as i64;
    assert_eq!(errors, 1);
}

#[test]
fn index_source_and_symbol_at_innermost() {
    let src =
        "mod a {\n    pub fn outer() {\n        let x = 1;\n    }\n    pub fn inner() {}\n}\n";
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let outer = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "outer")
        .unwrap();
    let text = idx.source(&outer.id).unwrap().unwrap();
    assert!(text.contains("pub fn outer"));
    assert!(!text.contains("pub fn inner"));

    let at = idx.symbol_at("src/lib.rs", 3).unwrap().unwrap();
    assert_eq!(at.name, "outer");
}

#[test]
fn index_tokens_count_is_the_estimator() {
    assert_eq!(teff_core::tokens::count(""), 0);
    assert!(teff_core::tokens::count("hello world") > 0);
}

#[test]
fn index_find_db_struct_first_over_open_and_db_methods() {
    let src = concat!(
        "pub struct Db;\n",
        "impl Db {\n",
        "    pub fn open() -> Db { Db }\n",
        "    pub fn get(&self) {}\n",
        "}\n",
        "fn db() {}\n",
        "mod env {\n",
        "    pub fn db() {}\n",
        "}\n",
        "pub fn use_db() {\n",
        "    let x = Db::open();\n",
        "    db();\n",
        "    crate::env::db();\n",
        "    x.get();\n",
        "}\n",
    );
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let hits = idx.find("Db", 5).unwrap();
    assert!(!hits.is_empty(), "{hits:?}");
    assert_eq!(hits[0].name, "Db");
    assert_eq!(hits[0].kind, SymbolKind::Struct);
}

#[test]
fn index_find_exact_case_before_higher_ranked_insensitive() {
    let src = concat!(
        "struct Db;\n",
        "pub fn db() {}\n",
        "fn a() { db(); }\n",
        "fn b() { db(); }\n",
        "fn c() { db(); }\n",
    );
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let syms = idx.file_symbols("src/lib.rs").unwrap();
    let db_fn = syms.iter().find(|s| s.name == "db").unwrap();
    let db_st = syms.iter().find(|s| s.name == "Db").unwrap();
    assert!(
        db_fn.rank > db_st.rank,
        "fn db rank {} should exceed unused struct {}",
        db_fn.rank,
        db_st.rank
    );
    let hits = idx.find("Db", 5).unwrap();
    assert_eq!(hits[0].name, "Db");
    assert_eq!(hits[0].kind, SymbolKind::Struct);
}

// `find` through SQL, and the rank that is computed only when asked for.

const FIND_SRC: &str = concat!(
    "pub struct Db;\n",
    "impl Db {\n",
    "    pub fn open() -> Db { Db }\n",
    "    pub fn get(&self, key: &str) -> Option<String> { None }\n",
    "}\n",
    "fn db() {}\n",
    "mod env {\n",
    "    pub fn db() {}\n",
    "    pub fn open_env() {}\n",
    "}\n",
    "pub fn use_db() {\n",
    "    let x = Db::open();\n",
    "    db();\n",
    "    crate::env::db();\n",
    "    x.get(\"k\");\n",
    "}\n",
);

const FIND_TS: &str = concat!(
    "export class Store {\n",
    "  get(key: string): number { return 1; }\n",
    "  open(): Store { return this; }\n",
    "}\n",
    "export function openStore(): Store { return new Store(); }\n",
    "export function db(): number { return 2; }\n",
);

const FIND_PY: &str = concat!(
    "class Cache:\n",
    "    def get(self, key):\n",
    "        return None\n",
    "\n",
    "def open_cache():\n",
    "    return Cache()\n",
    "\n",
    "def DB():\n",
    "    pass\n",
);

fn find_fixture() -> (tempfile::TempDir, Arc<Db>, CodeIndex) {
    let dir = tempfile::tempdir().unwrap();
    for (path, src) in [
        ("src/lib.rs", FIND_SRC),
        ("web/store.ts", FIND_TS),
        ("py/cache.py", FIND_PY),
    ] {
        let p = dir.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, src).unwrap();
    }
    let db = open_code(&StorePaths::at(dir.path())).unwrap().db;
    let idx = CodeIndex::open(db.clone(), dir.path().to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    (dir, db, idx)
}

#[test]
fn index_find_through_sql_returns_what_the_in_memory_search_returned() {
    let (_dir, _db, idx) = find_fixture();
    let queries = [
        "Db", "db", "DB", "open", "Open", "Db::open", "env::db", "crate::env::db", "Store.get",
        "use_db", "u", "us", "use", "get", "&self", "fn", "Option<", "string", "String", "key",
        "", "::", ".", "x", "open_", "Cache", "cache", "zzz", "d", "o",
    ];
    for q in queries {
        for limit in [1, 2, 3, 5, 100, usize::MAX] {
            let sql = idx.find(q, limit).unwrap();
            let reference = idx.find_reference(q, limit).unwrap();
            assert_eq!(sql, reference, "query {q:?} limit {limit}");
        }
    }
    assert!(idx.find("Db", 0).unwrap().is_empty());
    assert!(idx.find("open", 100).unwrap().len() > 3, "the fixture has several matches");
}

#[test]
fn index_find_reads_through_indexes_and_the_trigram_table_not_the_whole_symbols_table() {
    let (_dir, _db, idx) = find_fixture();
    let plan = idx.explain_find("open_env", 5).unwrap();
    let text = plan.join("\n");
    for tier in 1..=3 {
        let lines: Vec<_> = plan.iter().filter(|l| l.starts_with(&format!("tier {tier}:"))).collect();
        assert!(
            lines.iter().any(|l| l.contains("SEARCH") && l.contains("INDEX symbols_")),
            "tier {tier} uses an index:\n{text}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("SCAN s") || l.contains("SCAN symbols")),
            "tier {tier} does not scan the symbols table:\n{text}"
        );
    }
    let tier4: Vec<_> = plan.iter().filter(|l| l.starts_with("tier 4:")).collect();
    assert!(
        tier4.iter().any(|l| l.contains("symbols_tri")),
        "the signature tier asks the trigram table:\n{text}"
    );
    assert!(
        !tier4.iter().any(|l| l.contains("SCAN s ") || l.ends_with("SCAN s")),
        "{text}"
    );
}

#[test]
fn index_find_returns_only_the_top_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut src = String::new();
    for i in 0..300 {
        src.push_str(&format!("pub fn handler_{i}() {{}}\n"));
    }
    std::fs::write(dir.path().join("lib.rs"), src).unwrap();
    let db = open_code(&StorePaths::at(dir.path())).unwrap().db;
    let idx = CodeIndex::open(db, dir.path().to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    let hits = idx.find("handler", 7).unwrap();
    assert_eq!(hits.len(), 7);
    assert_eq!(hits, idx.find_reference("handler", 7).unwrap());
}

fn rank_flag(db: &Db) -> String {
    db.read(|c| {
        Ok(c.query_row(
            "SELECT value FROM index_meta WHERE key = 'rank_dirty'",
            [],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

fn stamp_file(path: &std::path::Path, secs: u64) {
    let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

#[test]
fn index_rank_runs_only_when_asked_and_only_after_the_graph_changed() {
    let (dir, db, idx) = find_fixture();
    assert_eq!(rank_flag(&db), "1", "a build leaves the rank to the first reader");
    let first = idx.find("Db", 3).unwrap();
    assert_eq!(rank_flag(&db), "0");
    assert!(first.iter().any(|s| s.rank > 0.0));

    // A comment edit changes lines, not the graph: the stored ranks stay valid.
    let lib = dir.path().join("src/lib.rs");
    std::fs::write(&lib, format!("// note\n{FIND_SRC}")).unwrap();
    stamp_file(&lib, 10);
    idx.ensure().unwrap();
    assert_eq!(rank_flag(&db), "0");
    let again = idx.find("Db", 3).unwrap();
    let ranks = |v: &[teff_core::index::Symbol]| v.iter().map(|s| (s.id.0.clone(), s.rank)).collect::<Vec<_>>();
    assert_eq!(ranks(&first), ranks(&again));

    // A new function changes it: the next reader recomputes once.
    std::fs::write(&lib, format!("{FIND_SRC}pub fn another() {{ use_db(); }}\n")).unwrap();
    stamp_file(&lib, 11);
    idx.ensure().unwrap();
    assert_eq!(rank_flag(&db), "1");
    let _ = idx.top_symbols("src/lib.rs", 3).unwrap();
    assert_eq!(rank_flag(&db), "0");
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
}

#[test]
fn index_map_matches_the_full_ranked_list_within_budget() {
    let (_dir, _db, idx) = find_fixture();
    for budget in [0, 5, 20, 60, 100_000] {
        for scope in [None, Some("src"), Some("web/"), Some("src/lib.rs"), Some("nowhere")] {
            let m = idx.map(scope, budget).unwrap();
            let mut all = idx.find_reference("", usize::MAX).unwrap();
            if let Some(scope) = scope {
                let prefix = scope.trim_end_matches('/');
                all.retain(|s| s.file == prefix || s.file.starts_with(&format!("{prefix}/")));
            }
            assert_eq!(m.total, all.len(), "scope {scope:?} budget {budget}");
            assert!(m.tokens <= budget, "scope {scope:?} budget {budget}: {}", m.tokens);
            if budget >= 100_000 {
                assert_eq!(m.shown, all.len());
            }
        }
    }
}

#[test]
fn index_find_survives_a_vacuum_that_renumbers_rows() {
    let (dir, db, idx) = find_fixture();
    std::fs::remove_file(dir.path().join("py/cache.py")).unwrap();
    idx.ensure().unwrap();
    db.read(|c| Ok(c.execute_batch("VACUUM")?)).unwrap();
    let lib = dir.path().join("src/lib.rs");
    std::fs::write(&lib, format!("{FIND_SRC}pub fn open_late(key: &str) -> Option<String> {{ None }}\n")).unwrap();
    stamp_file(&lib, 20);
    idx.ensure().unwrap();
    for q in ["open", "Option<", "key", "get", "late", "Db"] {
        assert_eq!(idx.find(q, 50).unwrap(), idx.find_reference(q, 50).unwrap(), "query {q:?}");
    }
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
}

fn set_state(db: &Db, state: &str) {
    let state = state.to_string();
    db.write(move |tx| {
        tx.execute("UPDATE index_meta SET value = ?1 WHERE key = 'state'", [state])?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn index_reads_during_a_build_use_the_stored_ranks_and_the_next_read_after_it_ranks_once() {
    let (_dir, db, idx) = find_fixture();
    assert_eq!(rank_flag(&db), "1", "a build leaves the rank to the first reader");

    set_state(&db, "building");
    for _ in 0..3 {
        let _ = idx.find("Db", 3).unwrap();
        let _ = idx.top_symbols("src/lib.rs", 3).unwrap();
        let _ = idx.map(None, 50).unwrap();
    }
    assert_eq!(idx.rank_runs(), 0, "no PageRank while a build is writing");
    assert_eq!(rank_flag(&db), "1");

    set_state(&db, "ready");
    let _ = idx.find("Db", 3).unwrap();
    assert_eq!(idx.rank_runs(), 1);
    assert_eq!(rank_flag(&db), "0");
    let _ = idx.find("Db", 3).unwrap();
    assert_eq!(idx.rank_runs(), 1, "ranks are valid again: no second run");
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
}
