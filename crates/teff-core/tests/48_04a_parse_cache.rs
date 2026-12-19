//! The shared parse cache: entries by content hash, blob links, and a build that uses it without changing its rows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use teff_core::index::parse_cache::{EXTRACTOR_VERSION, Extraction, ParseCache, key};
use teff_core::index::{CodeIndex, Lang, open_code};
use teff_core::sha::sha256_hex;
use teff_store::StorePaths;

const RUST: &str = "pub fn alpha() {\n    beta();\n}\n\npub fn beta() {}\n";
const TS: &str = "export function alpha() {\n    beta();\n}\n\nexport function beta() {}\n";

fn write(dir: &Path, path: &str, body: &str) {
    let p = dir.join(path);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

/// A project folder of three Rust files.
fn project_files() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/a.rs", RUST);
    write(dir.path(), "src/b.rs", "pub fn gamma() {\n    alpha();\n}\n");
    write(dir.path(), "src/c.rs", "pub fn delta() {}\n");
    dir
}

/// An index over `root` with its own database, as another project of the library would have.
fn index_over(root: &Path) -> (CodeIndex, tempfile::TempDir) {
    let store = tempfile::tempdir().unwrap();
    let db = open_code(&StorePaths::at(store.path())).unwrap().db;
    (CodeIndex::open(db, root.to_path_buf()).unwrap(), store)
}

fn cache_in(dir: &Path) -> (Arc<ParseCache>, PathBuf) {
    let path = dir.join("parse-cache.db");
    (Arc::new(ParseCache::open(&path).unwrap()), path)
}

fn rust_key(source: &str) -> String {
    key(EXTRACTOR_VERSION, Lang::Rust, &sha256_hex(source.as_bytes()))
}

#[test]
fn put_then_get_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, _) = cache_in(dir.path());
    let extraction = Extraction::of(RUST, Lang::Rust);
    let k = rust_key(RUST);
    assert_eq!(cache.get(&k), None);
    cache.put(&k, &extraction);
    assert_eq!(cache.get(&k), Some(extraction));
}

#[test]
fn undecodable_row_is_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, path) = cache_in(dir.path());
    let extraction = Extraction::of(RUST, Lang::Rust);
    let k = rust_key(RUST);
    cache.put(&k, &extraction);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let changed = conn.execute("UPDATE entries SET bytes = x'00ff00' WHERE key = ?1", [k.as_str()]).unwrap();
    assert_eq!(changed, 1);
    assert_eq!(cache.get(&k), None);
    cache.put(&k, &extraction);
    assert_eq!(cache.get(&k), Some(extraction));
}

#[test]
fn key_includes_language_and_version() {
    let hash = sha256_hex(b"same bytes");
    let rust = key(EXTRACTOR_VERSION, Lang::Rust, &hash);
    let ts = key(EXTRACTOR_VERSION, Lang::TypeScript, &hash);
    let next = key(EXTRACTOR_VERSION + 1, Lang::Rust, &hash);
    assert!(rust != ts && rust != next && ts != next, "{rust} {ts} {next}");

    let dir = tempfile::tempdir().unwrap();
    let (cache, _) = cache_in(dir.path());
    let (as_rust, as_ts, as_next) = (Extraction::of(RUST, Lang::Rust), Extraction::of(TS, Lang::TypeScript), Extraction::of("pub fn other() {}\n", Lang::Rust));
    assert!(as_rust != as_ts && as_rust != as_next);
    cache.put(&rust, &as_rust);
    cache.put(&ts, &as_ts);
    cache.put(&next, &as_next);
    assert_eq!(cache.get(&rust), Some(as_rust));
    assert_eq!(cache.get(&ts), Some(as_ts));
    assert_eq!(cache.get(&next), Some(as_next));
}

#[test]
fn blob_link_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, _) = cache_in(dir.path());
    let hash = sha256_hex(RUST.as_bytes());
    cache.link("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", &hash);
    assert_eq!(cache.lookup("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"), Some(hash));
    assert_eq!(cache.lookup("0000000000000000000000000000000000000000"), None);
}

#[test]
fn hit_equals_miss() {
    let files = project_files();
    let (cold, _keep_cold) = index_over(files.path());
    cold.rebuild().unwrap();

    let cache_dir = tempfile::tempdir().unwrap();
    let (cache, _) = cache_in(cache_dir.path());
    let (first, _keep_first) = index_over(files.path());
    first.set_parse_cache(cache.clone());
    first.rebuild().unwrap();
    let (warm, _keep_warm) = index_over(files.path());
    warm.set_parse_cache(cache);
    warm.rebuild().unwrap();

    assert_eq!(warm.dump().unwrap(), cold.dump().unwrap());
    assert_eq!(first.dump().unwrap(), cold.dump().unwrap());
}

#[test]
fn warm_cache_skips_extract() {
    let files = project_files();
    let cache_dir = tempfile::tempdir().unwrap();
    let (cache, _) = cache_in(cache_dir.path());
    let (first, _keep_first) = index_over(files.path());
    first.set_parse_cache(cache.clone());
    first.rebuild().unwrap();
    assert_eq!(first.files_parsed(), 3, "a cold cache parses every file");

    let (second, _keep_second) = index_over(files.path());
    second.set_parse_cache(cache);
    second.rebuild().unwrap();
    assert_eq!(second.files_parsed(), 0, "the same content is not parsed again");
    assert!(!second.find("gamma", 1).unwrap().is_empty());
}

#[test]
fn changed_file_reparses_whole() {
    let files = project_files();
    let cache_dir = tempfile::tempdir().unwrap();
    let (cache, _) = cache_in(cache_dir.path());
    let (idx, _keep) = index_over(files.path());
    idx.set_parse_cache(cache);
    idx.rebuild().unwrap();
    let before = idx.files_parsed();
    assert_eq!(before, 3);

    write(files.path(), "src/c.rs", "pub fn delta() {}\n\npub fn added_later() {}\n");
    idx.ensure().unwrap();
    assert_eq!(idx.files_parsed() - before, 1, "only the edited file reaches the extractor");
    let names: Vec<String> = idx.file_symbols("src/c.rs").unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["delta", "added_later"]);
}

#[test]
fn cache_failure_is_not_fatal() {
    let files = project_files();
    let (cold, _keep_cold) = index_over(files.path());
    cold.rebuild().unwrap();

    let nowhere = tempfile::tempdir().unwrap();
    assert!(ParseCache::open(nowhere.path()).is_err(), "a folder is not a cache file");
    let (idx, _keep) = index_over(files.path());
    idx.rebuild().unwrap();
    assert_eq!(idx.dump().unwrap(), cold.dump().unwrap());

    let cache_dir = tempfile::tempdir().unwrap();
    let (cache, path) = cache_in(cache_dir.path());
    rusqlite::Connection::open(&path).unwrap().execute_batch("DROP TABLE entries; DROP TABLE blobs;").unwrap();
    let (broken, _keep_broken) = index_over(files.path());
    broken.set_parse_cache(cache);
    broken.rebuild().unwrap();
    assert_eq!(broken.dump().unwrap(), cold.dump().unwrap());
}

#[test]
fn set_parse_cache_once() {
    let files = project_files();
    let warm_dir = tempfile::tempdir().unwrap();
    let (warm, _) = cache_in(warm_dir.path());
    let (first, _keep_first) = index_over(files.path());
    first.set_parse_cache(warm.clone());
    first.rebuild().unwrap();

    let empty_dir = tempfile::tempdir().unwrap();
    let (empty, _) = cache_in(empty_dir.path());
    let (second, _keep_second) = index_over(files.path());
    second.set_parse_cache(warm);
    second.set_parse_cache(empty);
    second.rebuild().unwrap();
    assert_eq!(second.files_parsed(), 0, "the first cache stays attached");
}
