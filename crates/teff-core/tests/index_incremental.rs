use std::sync::Arc;

use teff_core::index::{CodeIndex, IndexOptions};
use teff_store::Db;

struct Lcg(u32);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(self.0) / 4_294_967_296.0
    }

    fn pick(&mut self, n: usize) -> usize {
        ((self.next_f64() * n as f64) as usize).min(n.saturating_sub(1))
    }
}

fn open(dir: &std::path::Path) -> CodeIndex {
    let db = Db::open(&dir.join("teff.db")).unwrap();
    CodeIndex::open(Arc::new(db), dir.to_path_buf()).unwrap()
}

fn write(root: &std::path::Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

fn src_for(name: &str, extra_call: bool) -> String {
    let call = if extra_call { "  helper();\n" } else { "" };
    format!("export function {name}() {{\n{call}  return 1;\n}}\nexport function helper() {{}}\n")
}

#[test]
fn index_incremental_dump_matches_fresh_rebuild_after_50_edits() {
    let dir = tempfile::tempdir().unwrap();
    let files = ["src/one.ts", "src/two.ts", "src/three.ts"];
    write(dir.path(), files[0], &src_for("alpha", false));
    write(dir.path(), files[1], &src_for("beta", true));
    write(dir.path(), files[2], &src_for("gamma", false));
    write(
        dir.path(),
        "src/keep.ts",
        "export function keep() { return 1; }\n",
    );

    let idx = open(dir.path());
    idx.rebuild().unwrap();

    let mut rng = Lcg(42);
    let names = ["alpha", "beta", "gamma", "delta", "echo"];
    for i in 0..50 {
        let kind = rng.pick(6);
        let file = files[rng.pick(files.len())];
        match kind {
            0 => {
                // rename a function by rewriting the file
                let name = names[rng.pick(names.len())];
                write(dir.path(), file, &src_for(name, rng.next_f64() > 0.5));
            }
            1 => {
                // add a call
                write(
                    dir.path(),
                    file,
                    &src_for(names[rng.pick(names.len())], true),
                );
            }
            2 => {
                // delete a file (keep at least one)
                let _ = std::fs::remove_file(dir.path().join(file));
            }
            3 => {
                // add a file
                let extra = format!("src/extra{i}.ts");
                write(
                    dir.path(),
                    &extra,
                    &src_for(names[rng.pick(names.len())], false),
                );
                idx.mark_dirty(&extra).unwrap();
            }
            4 => {
                // edit a comment
                let body = format!(
                    "// tick {i}\n{}",
                    src_for(names[rng.pick(names.len())], false)
                );
                write(dir.path(), file, &body);
            }
            _ => {
                // move a function between files
                let name = names[rng.pick(names.len())];
                write(dir.path(), file, "export function leftover() {}\n");
                let dest = files[rng.pick(files.len())];
                write(dir.path(), dest, &src_for(name, false));
                idx.mark_dirty(dest).unwrap();
            }
        }
        idx.mark_dirty(file).unwrap();
        if (i + 1) % 5 == 0 {
            idx.reconcile().unwrap();
        }
    }
    idx.reconcile().unwrap();
    let incremental = idx.dump().unwrap();

    let fresh_db = dir.path().join("fresh.db");
    let fresh = CodeIndex::open(
        Arc::new(Db::open(&fresh_db).unwrap()),
        dir.path().to_path_buf(),
    )
    .unwrap();
    fresh.rebuild().unwrap();
    let rebuilt = fresh.dump().unwrap();
    assert_eq!(incremental, rebuilt);
}

// The incremental engine against the whole algorithm run in memory over the tree on disk.

use std::time::{Duration, SystemTime};

fn put(root: &std::path::Path, rel: &str, body: &str, tick: u64) {
    write(root, rel, body);
    stamp(root, rel, tick);
}

/// Sets a distinct modification time, so a change is seen whatever the file system's clock grain.
fn stamp(root: &std::path::Path, rel: &str, tick: u64) {
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + tick);
    let f = std::fs::File::options()
        .write(true)
        .open(root.join(rel))
        .unwrap();
    f.set_modified(t).unwrap();
}

fn opened(dir: &std::path::Path) -> (Arc<Db>, CodeIndex) {
    let db = Arc::new(Db::open(&dir.join("teff.db")).unwrap());
    let idx = CodeIndex::open(db.clone(), dir.to_path_buf()).unwrap();
    (db, idx)
}

const NAMES: [&str; 5] = ["alpha", "beta", "gamma", "helper", "sub"];

fn cap(n: &str) -> String {
    let mut c = n.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

fn body_for(path: &str, v: usize, n: &str) -> String {
    let c = cap(n);
    if path.ends_with(".ts") {
        match v % 6 {
            0 => format!("export function {n}() {{ helper(); }}\nexport function helper() {{}}\n"),
            1 => format!(
                "import {{ alpha as al }} from './a';\nexport function {n}() {{ al(); beta(); }}\n"
            ),
            2 => format!(
                "import * as ns from './b';\nexport function {n}() {{ ns.beta(); }}\nexport class Box {{ run() {{ this.go(); }} go() {{}} }}\n"
            ),
            3 => format!("function local() {{}}\nexport function {n}() {{ local(); new Box(); }}\n"),
            4 => format!(
                "import {{ sub }} from './sub';\nexport function {n}() {{ sub(); alpha(); }}\nexport const sub2 = 1;\n"
            ),
            _ => "export const x = 1;\n".into(),
        }
    } else if path.ends_with(".rs") {
        match v % 4 {
            0 => format!("pub fn {n}() {{ go(); util::go(); }}\n"),
            1 => format!(
                "pub struct Foo;\nimpl Foo {{\n    pub fn new() -> Foo {{ Foo }}\n}}\npub fn {n}() {{ Foo::new(); }}\n"
            ),
            2 => format!("use crate::util::go;\npub fn {n}() {{ go(); helper(); }}\n"),
            _ => format!("pub fn go() {{ helper(); }}\npub fn {n}() {{}}\n"),
        }
    } else if path.ends_with(".py") {
        match v % 4 {
            0 => format!("def {n}():\n    helper()\n\ndef helper():\n    pass\n"),
            1 => format!("from .mod import helper\n\ndef {n}():\n    helper()\n"),
            2 => format!("import pkg\n\ndef {n}():\n    pkg.helper()\n"),
            _ => format!(
                "class K:\n    def run(self):\n        self.go()\n    def go(self):\n        pass\n\ndef {n}():\n    pass\n"
            ),
        }
    } else if path == "main.go" {
        if v.is_multiple_of(2) {
            format!("package main\n\nimport \"x/svc\"\n\nfunc main() {{ svc.Helper(); svc.{c}() }}\n")
        } else {
            "package main\n\nfunc main() {}\n".into()
        }
    } else {
        match v % 3 {
            0 => format!("package svc\n\nfunc {c}() {{ Helper() }}\n\nfunc Helper() {{}}\n"),
            1 => format!("package svc\n\nfunc {c}() {{}}\n"),
            _ => format!("package svc\n\ntype T struct{{}}\n\nfunc (t T) {c}() {{}}\n"),
        }
    }
}

const POOL: [&str; 15] = [
    "web/a.ts",
    "web/b.ts",
    "web/c.ts",
    "web/sub/index.ts",
    "web/d.ts",
    "src/lib.rs",
    "src/util.rs",
    "src/other/mod.rs",
    "app.py",
    "pkg/__init__.py",
    "pkg/mod.py",
    "svc/a.go",
    "svc/b.go",
    "svc/c.go",
    "main.go",
];

fn same_as_reference(idx: &CodeIndex, step: usize) {
    let incremental = idx.dump().unwrap();
    let reference = idx.reference_dump().unwrap();
    assert_eq!(incremental, reference, "diverged after step {step}");
}

fn edge_count(idx: &CodeIndex) -> usize {
    idx.dump()
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("E\t"))
        .count()
}

#[test]
fn index_incremental_equals_the_full_algorithm_across_languages() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    let mut rng = Lcg(7);
    let mut tick = 0u64;
    for p in POOL {
        tick += 1;
        let n = NAMES[rng.pick(NAMES.len())];
        put(dir.path(), p, &body_for(p, rng.pick(12), n), tick);
    }
    idx.ensure().unwrap();
    same_as_reference(&idx, 0);

    let mut edges_seen = 0;
    for step in 1..=90 {
        tick += 1;
        let p = POOL[rng.pick(POOL.len())];
        match rng.pick(9) {
            0..=4 => {
                let n = NAMES[rng.pick(NAMES.len())];
                put(dir.path(), p, &body_for(p, rng.pick(12), n), tick);
            }
            5 => {
                let _ = std::fs::remove_file(dir.path().join(p));
            }
            6 => {
                // Same bytes, new modification time.
                if let Ok(text) = std::fs::read_to_string(dir.path().join(p)) {
                    put(dir.path(), p, &text, tick);
                }
            }
            7 => {
                let n = NAMES[rng.pick(NAMES.len())];
                put(dir.path(), p, &body_for(p, rng.pick(12), n), tick);
                idx.mark_dirty(p).unwrap();
            }
            _ => {
                // A path marked dirty that never existed.
                idx.mark_dirty("web/ghost.ts").unwrap();
            }
        }
        if rng.next_f64() < 0.6 {
            idx.ensure().unwrap();
            if step % 3 == 0 {
                same_as_reference(&idx, step);
                edges_seen += edge_count(&idx);
            }
        }
    }
    idx.ensure().unwrap();
    same_as_reference(&idx, 999);
    assert!(
        edges_seen > 0,
        "the fixture never produced an edge, so the comparison proves nothing"
    );
}

#[test]
fn index_ensure_sees_files_changed_outside_the_session_without_a_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    put(dir.path(), "src/a.rs", "pub fn one() {}\n", 1);
    put(dir.path(), "src/b.rs", "pub fn gone() {}\n", 1);
    idx.ensure().unwrap();
    assert_eq!(idx.file_symbols("src/a.rs").unwrap().len(), 1);

    put(dir.path(), "src/a.rs", "pub fn one() {}\npub fn two() {}\n", 2);
    put(dir.path(), "src/c.rs", "pub fn three() {}\n", 2);
    std::fs::remove_file(dir.path().join("src/b.rs")).unwrap();
    let report = idx.ensure().unwrap();
    assert_eq!(report.files_removed, 1);
    let names: Vec<_> = idx
        .file_symbols("src/a.rs")
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["one", "two"]);
    assert_eq!(idx.file_symbols("src/c.rs").unwrap().len(), 1);
    assert!(idx.file_symbols("src/b.rs").unwrap().is_empty());
    same_as_reference(&idx, 0);
}

#[test]
fn index_a_file_is_reread_only_when_its_time_or_size_differ() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    put(dir.path(), "a.rs", "pub fn aaaa() {}\n", 1);
    idx.ensure().unwrap();

    // Different bytes, same size and same time: the stored row is trusted.
    put(dir.path(), "a.rs", "pub fn bbbb() {}\n", 1);
    idx.ensure().unwrap();
    assert_eq!(idx.file_symbols("a.rs").unwrap()[0].name, "aaaa");

    // A mark forces the read.
    idx.mark_dirty("a.rs").unwrap();
    idx.reconcile().unwrap();
    assert_eq!(idx.file_symbols("a.rs").unwrap()[0].name, "bbbb");

    // A new time alone re-reads it too.
    put(dir.path(), "a.rs", "pub fn cccc() {}\n", 2);
    idx.ensure().unwrap();
    assert_eq!(idx.file_symbols("a.rs").unwrap()[0].name, "cccc");
}

fn rows_of(db: &Db) -> Vec<(String, i64)> {
    db.read(|c| {
        let mut s = c.prepare("SELECT path, indexed_at FROM index_files ORDER BY path")?;
        Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

#[test]
fn index_one_changed_file_rewrites_only_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (db, idx) = opened(dir.path());
    for i in 0..80 {
        put(
            dir.path(),
            &format!("src/m{i}.rs"),
            &format!("pub fn f{i}() {{ g{i}(); }}\nfn g{i}() {{}}\n"),
            1,
        );
    }
    idx.ensure().unwrap();
    let full = idx.rows_written();
    assert!(full > 80 * 3, "the first build writes every file: {full}");

    // Nothing changed: nothing is written.
    let before = idx.rows_written();
    idx.ensure().unwrap();
    assert_eq!(idx.rows_written(), before);

    // Same bytes, new time: the stat is refreshed and no symbol or edge is touched.
    let stamps = rows_of(&db);
    std::thread::sleep(Duration::from_millis(5));
    stamp(dir.path(), "src/m3.rs", 5);
    idx.ensure().unwrap();
    assert!(idx.rows_written() - before <= 1, "{}", idx.rows_written() - before);
    assert_eq!(rows_of(&db), stamps, "no file row was rewritten");

    // One body edit: its own rows and nothing else.
    let before = idx.rows_written();
    put(dir.path(), "src/m7.rs", "// edited\npub fn f7() { g7(); }\nfn g7() {}\n", 6);
    std::thread::sleep(Duration::from_millis(5));
    idx.ensure().unwrap();
    let delta = idx.rows_written() - before;
    assert!(delta > 0 && delta <= 12, "rows written for one edit: {delta}");
    let after = rows_of(&db);
    let changed: Vec<_> = after
        .iter()
        .zip(&stamps)
        .filter(|(a, b)| a != b)
        .map(|(a, _)| a.0.clone())
        .collect();
    assert_eq!(changed, ["src/m7.rs"]);
    same_as_reference(&idx, 0);

    // A new exported function: the rows of that file, plus the files that call that name (none here).
    let before = idx.rows_written();
    put(
        dir.path(),
        "src/m9.rs",
        "pub fn f9() { g9(); }\nfn g9() {}\npub fn extra() {}\n",
        7,
    );
    idx.ensure().unwrap();
    assert!(idx.rows_written() - before <= 14, "{}", idx.rows_written() - before);
    same_as_reference(&idx, 1);
}

#[test]
fn index_a_new_export_re_resolves_only_the_files_that_mention_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let (db, idx) = opened(dir.path());
    put(dir.path(), "web/user.ts", "export function run() { target(); }\n", 1);
    put(
        dir.path(),
        "web/other.ts",
        "export function walk() { unrelated(); }\nexport function unrelated() {}\n",
        1,
    );
    put(dir.path(), "web/lib.ts", "export function target() {}\n", 1);
    idx.ensure().unwrap();
    same_as_reference(&idx, 0);
    assert_eq!(edge_count(&idx), 2);

    // A second export with the same name makes the call ambiguous: its edge goes.
    put(dir.path(), "web/lib2.ts", "export function target() {}\n", 2);
    let stamps = rows_of(&db);
    std::thread::sleep(Duration::from_millis(5));
    idx.ensure().unwrap();
    same_as_reference(&idx, 1);
    assert_eq!(edge_count(&idx), 1, "only walk -> unrelated is left");
    let moved: Vec<_> = rows_of(&db)
        .into_iter()
        .filter(|row| !stamps.contains(row))
        .map(|(path, _)| path)
        .collect();
    assert_eq!(moved, ["web/lib2.ts"], "no unaffected file row was rewritten");

    // Removing it brings the edge back.
    std::fs::remove_file(dir.path().join("web/lib2.ts")).unwrap();
    idx.ensure().unwrap();
    same_as_reference(&idx, 2);
    assert_eq!(edge_count(&idx), 2);
}

#[test]
fn index_an_older_layout_is_rebuilt_once_and_never_left_broken() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    // The tables as the first release made them, filled with rows of that layout.
    db.write(|tx| {
        tx.execute(
            "INSERT INTO index_files (path, lang, hash, lines, dirty, refs, error, indexed_at)
             VALUES ('old.rs', 'rust', 'x', 1, 0, '{\"calls\":[],\"imports\":[]}', NULL, 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported, rank)
             VALUES ('aaaaaaaa', 'old.rs', 'stale', 'stale', 'function', 'fn stale()', 1, 1, 1, 0)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    put(dir.path(), "new.rs", "pub fn fresh() {}\n", 1);

    let idx = CodeIndex::open(db.clone(), dir.path().to_path_buf()).unwrap();
    assert_eq!(idx.indexed_files().unwrap(), 0, "the old rows were cleared");
    idx.ensure().unwrap();
    let names: Vec<_> = idx.find("", 10).unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["fresh"]);
    same_as_reference(&idx, 0);

    // Opening again changes nothing.
    let again = CodeIndex::open(db, dir.path().to_path_buf()).unwrap();
    assert_eq!(again.indexed_files().unwrap(), 1);
}

#[test]
fn index_a_hash_collision_falls_back_to_the_full_recompute() {
    let dir = tempfile::tempdir().unwrap();
    let (db, idx) = opened(dir.path());
    put(dir.path(), "web/a.ts", &body_for("web/a.ts", 0, "alpha"), 1);
    put(dir.path(), "web/b.ts", &body_for("web/b.ts", 1, "beta"), 1);
    idx.ensure().unwrap();

    // The store says some id was rehashed: the next change recomputes everything and resets it.
    db.write(|tx| {
        tx.execute("UPDATE index_meta SET value = '1' WHERE key = 'collisions'", [])?;
        Ok(())
    })
    .unwrap();
    put(dir.path(), "web/a.ts", &body_for("web/a.ts", 3, "gamma"), 2);
    idx.ensure().unwrap();
    same_as_reference(&idx, 0);
    let flag: String = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT value FROM index_meta WHERE key = 'collisions'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(flag, "0");

    put(dir.path(), "web/b.ts", &body_for("web/b.ts", 2, "beta"), 3);
    idx.ensure().unwrap();
    same_as_reference(&idx, 1);
}

#[test]
fn index_a_new_file_that_changes_what_an_import_resolves_to_re_resolves_its_importers() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    // `./mod` resolves to mod.js; a second `util` elsewhere keeps the name ambiguous without the import.
    put(
        dir.path(),
        "web/user.ts",
        "import { util } from './mod';\nexport function run() { util(); }\n",
        1,
    );
    put(dir.path(), "web/mod.js", "export function util() {}\n", 1);
    put(dir.path(), "web/other.js", "export function util() {}\n", 1);
    // Go: the package is its lexicographically first file.
    put(dir.path(), "svc/b.go", "package svc\n\nfunc Helper() {}\n", 1);
    put(
        dir.path(),
        "cmd/main.go",
        "package main\n\nimport \"x/svc\"\n\nfunc main() { svc.Helper() }\n",
        1,
    );
    idx.ensure().unwrap();
    same_as_reference(&idx, 0);
    assert_eq!(edge_count(&idx), 2);

    // mod.ts wins over mod.js and has no `util`; a.go becomes the package and has no `Helper`.
    put(dir.path(), "web/mod.ts", "export function nothing() {}\n", 2);
    put(dir.path(), "svc/a.go", "package svc\n\nfunc Other() {}\n", 2);
    idx.ensure().unwrap();
    same_as_reference(&idx, 1);
    assert_eq!(edge_count(&idx), 0, "both imports now lead to files without the name");

    // And back.
    std::fs::remove_file(dir.path().join("web/mod.ts")).unwrap();
    std::fs::remove_file(dir.path().join("svc/a.go")).unwrap();
    idx.ensure().unwrap();
    same_as_reference(&idx, 2);
    assert_eq!(edge_count(&idx), 2);
}

fn indexed_paths(idx: &CodeIndex) -> Vec<String> {
    idx.dump()
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("F\t"))
        .filter_map(|l| l.split('\t').nth(1).map(str::to_string))
        .collect()
}

#[test]
fn index_a_turn_end_reconcile_stats_only_the_marked_files() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    for i in 0..40 {
        put(dir.path(), &format!("src/m{i}.rs"), &format!("pub fn f{i}() {{}}\n"), 1);
    }
    idx.ensure().unwrap();
    assert!(idx.files_stat() >= 40, "the session start walks the tree: {}", idx.files_stat());

    // An edit made outside the session is not looked for at a turn end.
    put(dir.path(), "src/m3.rs", "pub fn outside() {}\n", 2);
    put(dir.path(), "src/m5.rs", "pub fn inside() {}\n", 2);
    idx.mark_dirty("src/m5.rs").unwrap();
    let (stat, read) = (idx.files_stat(), idx.files_read());
    idx.reconcile().unwrap();
    assert_eq!(idx.files_stat() - stat, 1, "only the marked file was looked at");
    assert_eq!(idx.files_read() - read, 1);
    assert_eq!(idx.file_symbols("src/m5.rs").unwrap()[0].name, "inside");
    assert_eq!(idx.file_symbols("src/m3.rs").unwrap()[0].name, "f3");

    // Nothing marked: nothing is looked at.
    let stat = idx.files_stat();
    idx.reconcile().unwrap();
    assert_eq!(idx.files_stat(), stat);

    // The next session start finds the outside edit.
    idx.ensure().unwrap();
    assert_eq!(idx.file_symbols("src/m3.rs").unwrap()[0].name, "outside");
    same_as_reference(&idx, 0);
}

#[test]
fn index_a_marked_file_that_is_gone_is_removed_at_a_turn_end() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    put(dir.path(), "a.rs", "pub fn a() {}\n", 1);
    put(dir.path(), "b.rs", "pub fn b() {}\n", 1);
    idx.ensure().unwrap();
    std::fs::remove_file(dir.path().join("b.rs")).unwrap();
    idx.mark_dirty("b.rs").unwrap();
    let report = idx.reconcile().unwrap();
    assert_eq!(report.files_removed, 1);
    assert_eq!(indexed_paths(&idx), ["a.rs"]);
    same_as_reference(&idx, 0);
}

#[test]
fn index_go_root_files_neither_make_imports_ambiguous_nor_leave_importers_stale() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    put(dir.path(), "pkg/a.go", "package pkg\n\nfunc Helper() {}\n", 1);
    put(dir.path(), "main.go", "package main\n\nimport \"x/pkg\"\n\nfunc main() { pkg.Helper() }\n", 1);
    idx.ensure().unwrap();
    same_as_reference(&idx, 0);
    assert_eq!(edge_count(&idx), 1, "main.go at the root reaches pkg");

    // A second root file does not turn the import ambiguous, in either algorithm.
    put(dir.path(), "tool.go", "package main\n\nfunc Tool() {}\n", 2);
    idx.ensure().unwrap();
    same_as_reference(&idx, 1);
    assert_eq!(edge_count(&idx), 1);

    // An importer in a folder keeps its edge when a root file is added or removed.
    put(dir.path(), "cmd/run.go", "package main\n\nimport \"x/pkg\"\n\nfunc run() { pkg.Helper() }\n", 3);
    idx.ensure().unwrap();
    same_as_reference(&idx, 2);
    assert_eq!(edge_count(&idx), 2);
    std::fs::remove_file(dir.path().join("tool.go")).unwrap();
    idx.ensure().unwrap();
    same_as_reference(&idx, 3);
    put(dir.path(), "extra.go", "package main\n\nfunc Extra() {}\n", 4);
    idx.ensure().unwrap();
    same_as_reference(&idx, 4);
    assert_eq!(edge_count(&idx), 2);
}

#[test]
fn index_exclude_globs_and_the_language_list_are_honoured() {
    let files = [
        ("src/lib.rs", "pub fn lib() {}\n"),
        ("docs/example.rs", "pub fn example() {}\n"),
        ("web/app.ts", "export function app() {}\n"),
        ("tools/run.py", "def run():\n    pass\n"),
    ];
    let open_with = |dir: &std::path::Path, opts: IndexOptions| {
        let db = Arc::new(Db::open(&dir.join("teff.db")).unwrap());
        CodeIndex::open_with(db, dir.to_path_buf(), opts).unwrap()
    };

    let dir = tempfile::tempdir().unwrap();
    for (path, body) in files {
        put(dir.path(), path, body, 1);
    }
    let idx = open_with(dir.path(), IndexOptions { exclude: vec!["docs/**".into()], languages: Vec::new() });
    idx.ensure().unwrap();
    assert_eq!(indexed_paths(&idx), ["src/lib.rs", "tools/run.py", "web/app.ts"]);
    assert!(!idx.included("docs/example.rs"));
    assert!(idx.included("src/lib.rs"));
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
    // A marked excluded path is not picked up at a turn end either.
    idx.mark_dirty("docs/example.rs").unwrap();
    idx.reconcile().unwrap();
    assert_eq!(indexed_paths(&idx), ["src/lib.rs", "tools/run.py", "web/app.ts"]);

    let dir = tempfile::tempdir().unwrap();
    for (path, body) in files {
        put(dir.path(), path, body, 1);
    }
    let idx = open_with(dir.path(), IndexOptions { exclude: Vec::new(), languages: vec!["rust".into()] });
    idx.ensure().unwrap();
    assert_eq!(indexed_paths(&idx), ["docs/example.rs", "src/lib.rs"]);
    assert!(!idx.included("web/app.ts"));
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
}

#[test]
fn index_rejected_files_are_stored_read_once_and_never_counted_as_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    put(dir.path(), "ok.rs", "pub fn ok() {}\n", 1);
    put(dir.path(), "bundle.js", &format!("var a = {};\n", "1 + ".repeat(600)), 1);
    put(dir.path(), "bundle2.ts", &format!("const b = [{}];\n", "2, ".repeat(600)), 1);
    std::fs::write(dir.path().join("binary.py"), [0xff, 0xfe, 0x00, 0x41, 0xc3, 0x28]).unwrap();
    stamp(dir.path(), "binary.py", 1);

    let first = idx.ensure().unwrap();
    assert_eq!(first.files_removed, 0, "nothing was removed");
    assert_eq!(indexed_paths(&idx), ["ok.rs"]);
    let read = idx.files_read();
    assert_eq!(read, 4, "every file is read once");

    let second = idx.ensure().unwrap();
    assert_eq!(second.files_removed, 0);
    assert_eq!(idx.files_read(), read, "the rejected files were not read again");
    let writes = idx.rows_written();
    idx.ensure().unwrap();
    assert_eq!(idx.rows_written(), writes, "a third pass writes nothing");

    // A rejected file edited into an admitted one is indexed; an indexed one edited into a rejected one is removed.
    put(dir.path(), "bundle.js", "function small() {}\n", 2);
    put(dir.path(), "ok.rs", &format!("pub const A: i32 = {};\n", "1 + ".repeat(600) + "1"), 2);
    let third = idx.ensure().unwrap();
    assert_eq!(third.files_removed, 1, "ok.rs held symbols and is now rejected");
    assert_eq!(indexed_paths(&idx), ["bundle.js"]);
    same_as_reference(&idx, 0);
}

#[test]
fn index_a_same_size_edit_made_within_two_seconds_of_indexing_is_seen() {
    let dir = tempfile::tempdir().unwrap();
    let (_db, idx) = opened(dir.path());
    write(dir.path(), "a.rs", "pub fn aaaa() {}\n");
    idx.ensure().unwrap();
    assert_eq!(idx.file_symbols("a.rs").unwrap()[0].name, "aaaa");

    // Same size and the same modification time, as a coarse file-system clock would leave them.
    let path = dir.path().join("a.rs");
    let stamp_before = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "pub fn bbbb() {}\n").unwrap();
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(stamp_before).unwrap();
    idx.ensure().unwrap();
    assert_eq!(idx.file_symbols("a.rs").unwrap()[0].name, "bbbb");
    same_as_reference(&idx, 0);
}
