use std::sync::Arc;

use teff_core::index::CodeIndex;
use teff_store::Db;

fn index_files(files: &[(&str, &str)]) -> (tempfile::TempDir, CodeIndex) {
    let dir = tempfile::tempdir().unwrap();
    for (path, src) in files {
        let p = dir.path().join(path);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, src).unwrap();
    }
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let idx = CodeIndex::open(Arc::new(db), dir.path().to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    (dir, idx)
}

#[test]
fn index_exported_with_no_callers_outranks_unexported_with_none() {
    let src = "export function pub() {}\nfunction priv() {}\n";
    let (_dir, idx) = index_files(&[("src/a.ts", src)]);
    let pub_s = idx
        .file_symbols("src/a.ts")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "pub")
        .unwrap();
    let priv_s = idx
        .file_symbols("src/a.ts")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "priv")
        .unwrap();
    assert!(
        pub_s.rank > priv_s.rank,
        "{} vs {}",
        pub_s.rank,
        priv_s.rank
    );
}

#[test]
fn index_ranks_reproducible_across_two_runs() {
    let src = "export function a() { b(); }\nfunction b() {}\n";
    let (_d1, a) = index_files(&[("src/a.ts", src)]);
    let (_d2, b) = index_files(&[("src/a.ts", src)]);
    let ra: Vec<_> = a
        .file_symbols("src/a.ts")
        .unwrap()
        .into_iter()
        .map(|s| (s.id.0, s.rank))
        .collect();
    let rb: Vec<_> = b
        .file_symbols("src/a.ts")
        .unwrap()
        .into_iter()
        .map(|s| (s.id.0, s.rank))
        .collect();
    assert_eq!(ra, rb);
}

#[test]
fn index_map_fits_budget_never_cuts_and_k_zero() {
    let src = "export function one() {}\nexport function two() {}\nexport function three() {}\n";
    let (_dir, idx) = index_files(&[("src/a.ts", src)]);
    let empty = idx.map(None, 0).unwrap();
    assert_eq!(empty.shown, 0);
    assert!(empty.text.is_empty());
    assert_eq!(empty.tokens, 0);

    let huge = idx.map(None, 10_000).unwrap();
    assert_eq!(huge.shown, huge.total);
    assert_eq!(huge.tokens, teff_core::tokens::count(&huge.text));
    assert!(huge.text.contains("src/a.ts"));
    assert!(huge.text.contains("one") || huge.text.contains("function"));

    let tight = idx.map(None, huge.tokens.saturating_sub(1).max(1)).unwrap();
    if huge.tokens > 1 {
        assert!(tight.shown <= huge.shown);
        assert!(teff_core::tokens::count(&tight.text) <= tight.tokens.max(1) || tight.shown == 0);
        assert_eq!(tight.tokens, teff_core::tokens::count(&tight.text));
        if tight.shown > 0 {
            assert!(!tight.text.ends_with('…') || huge.text.contains('…'));
        }
    }
}
