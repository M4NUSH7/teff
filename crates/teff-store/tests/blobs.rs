use teff_store::{Db, blobs, rows};

fn setup() -> (tempfile::TempDir, std::path::PathBuf, Db) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("proj-00000000");
    let db = Db::open(&folder.join("teff.db")).unwrap();
    (dir, folder, db)
}

fn files_in(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn put_is_idempotent_and_get_round_trips() {
    let (_dir, folder, db) = setup();
    let data = b"full tool output".repeat(1000);
    let sha = blobs::put(&db, &folder, &data).unwrap();
    assert_eq!(sha.len(), 64);
    assert_eq!(blobs::put(&db, &folder, &data).unwrap(), sha);

    let path = blobs::blob_path(&folder, &sha);
    assert_eq!(path, folder.join("blobs").join(&sha[..2]).join(&sha));
    assert_eq!(files_in(path.parent().unwrap()), [sha.as_str()]);
    assert_eq!(blobs::get(&folder, &sha).unwrap(), data);

    let count: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM blobs", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(count, 1);
    let row = db.read(|c| rows::blob(c, &sha)).unwrap().unwrap();
    assert_eq!(row.bytes, data.len() as i64);
}

#[test]
fn known_hash() {
    let (_dir, folder, db) = setup();
    assert_eq!(
        blobs::put(&db, &folder, b"abc").unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn a_failed_write_leaves_no_partial_file() {
    let (_dir, folder, db) = setup();
    let data = b"cannot land";
    let target = "bf5cbbe58213eb25fdb4023263fe935637a063fc3c27171e532db9645b524745".to_string();
    // Occupy the final name with a directory so the rename into place fails.
    let path = blobs::blob_path(&folder, &target);
    std::fs::create_dir_all(&path).unwrap();
    assert!(blobs::put(&db, &folder, data).is_err());
    assert_eq!(files_in(path.parent().unwrap()), [target.as_str()]);
    assert!(path.is_dir());
    let row = db.read(|c| rows::blob(c, &target)).unwrap();
    assert!(row.is_none());
}

#[test]
fn get_rejects_bad_hashes_and_tampering() {
    let (_dir, folder, db) = setup();
    assert!(blobs::get(&folder, "../../etc/passwd").is_err());
    let sha = blobs::put(&db, &folder, b"original").unwrap();
    std::fs::write(blobs::blob_path(&folder, &sha), b"changed").unwrap();
    assert!(blobs::get(&folder, &sha).is_err());
}
