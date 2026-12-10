//! Content-addressed files under `<project folder>/blobs/<aa>/<sha256>`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::error::{Result, StoreError, io};
use crate::now_ms;
use crate::project::hex;

/// Stores `bytes` once and records its row once; returns the SHA-256 hex.
/// The file is written to a temporary name in the same folder and renamed into place, so a
/// failure never leaves a partial blob under its final name.
pub fn put(db: &Db, folder: &Path, bytes: &[u8]) -> Result<String> {
    let sha = hex(&Sha256::digest(bytes));
    let path = blob_path(folder, &sha);
    if !path.is_file() {
        write_atomically(&path, bytes)?;
    }
    let (row_sha, len) = (sha.clone(), bytes.len() as i64);
    db.write(move |tx| {
        tx.execute(
            "INSERT OR IGNORE INTO blobs (sha256, bytes, created_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![row_sha, len, now_ms()],
        )?;
        Ok(())
    })?;
    Ok(sha)
}

/// Reads a blob back and checks its hash.
pub fn get(folder: &Path, sha256: &str) -> Result<Vec<u8>> {
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(StoreError::Invalid(format!("not a sha256: {sha256}")));
    }
    let path = blob_path(folder, sha256);
    let bytes = std::fs::read(&path).map_err(io("read", &path))?;
    if hex(&Sha256::digest(&bytes)) != sha256 {
        return Err(StoreError::Invalid(format!(
            "blob {sha256} does not match its hash"
        )));
    }
    Ok(bytes)
}

pub fn blob_path(folder: &Path, sha256: &str) -> PathBuf {
    folder.join("blobs").join(&sha256[..2]).join(sha256)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().expect("blob path has a parent");
    std::fs::create_dir_all(dir).map_err(io("create", dir))?;
    let name = path
        .file_name()
        .expect("blob path has a name")
        .to_string_lossy();
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp).map_err(io("create", &tmp))?;
        f.write_all(bytes).map_err(io("write", &tmp))?;
        f.sync_all().map_err(io("sync", &tmp))?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(io("rename", &tmp))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
