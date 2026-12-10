//! Zip write, check and read for the archive: the check is what lets originals be deleted (24/10).

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, TimeZone, Timelike};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::memory::{MemoryError, Result};

/// Bytes of each file kept for the recall row.
const HEAD: usize = 64 * 1024;
const CHUNK: usize = 64 * 1024;
/// Files from this size on use zip64 headers.
const LARGE: u64 = 1 << 31;

const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn invalid(what: &str, error: impl std::fmt::Display) -> MemoryError {
    MemoryError::Invalid(format!("archive {what}: {error}"))
}

/// Running CRC-32 state; start at `!0`, finish with `!state`.
fn crc_update(mut state: u32, data: &[u8]) -> u32 {
    for byte in data {
        state = TABLE[((state ^ u32::from(*byte)) & 0xFF) as usize] ^ (state >> 8);
    }
    state
}

/// One file to put into the zip.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub modified_ms: i64,
}

/// What was written for one entry: the length and CRC of the bytes read, and their first bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub name: String,
    pub len: u64,
    pub crc: u32,
    pub head: Vec<u8>,
}

fn zip_time(ms: i64) -> Option<DateTime> {
    let local = Local.timestamp_millis_opt(ms).single()?;
    DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        u8::try_from(local.month()).ok()?,
        u8::try_from(local.day()).ok()?,
        u8::try_from(local.hour()).ok()?,
        u8::try_from(local.minute()).ok()?,
        u8::try_from(local.second()).ok()?,
    )
    .ok()
}

fn write_part(file: File, items: &[Item]) -> Result<Vec<Written>> {
    let mut zip = ZipWriter::new(BufWriter::new(file));
    let mut seen = HashSet::new();
    let mut written = Vec::with_capacity(items.len());
    let mut buffer = vec![0u8; CHUNK];
    for item in items {
        if item.name.is_empty() || !seen.insert(item.name.clone()) {
            return Err(invalid("entry", format!("duplicate or empty name `{}`", item.name)));
        }
        let mut source = File::open(&item.path).map_err(|e| invalid("read", format!("{}: {e}", item.path.display())))?;
        let size = source.metadata().map_err(|e| invalid("read", e))?.len();
        let mut options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(size >= LARGE);
        if let Some(time) = zip_time(item.modified_ms) {
            options = options.last_modified_time(time);
        }
        zip.start_file(item.name.as_str(), options).map_err(|e| invalid("write", e))?;
        let (mut state, mut len, mut head) = (!0u32, 0u64, Vec::new());
        loop {
            let n = source.read(&mut buffer).map_err(|e| invalid("read", format!("{}: {e}", item.path.display())))?;
            if n == 0 {
                break;
            }
            zip.write_all(&buffer[..n]).map_err(|e| invalid("write", e))?;
            state = crc_update(state, &buffer[..n]);
            len += n as u64;
            if head.len() < HEAD {
                let take = n.min(HEAD - head.len());
                head.extend_from_slice(&buffer[..take]);
            }
        }
        written.push(Written { name: item.name.clone(), len, crc: !state, head });
    }
    let mut inner = zip.finish().map_err(|e| invalid("write", e))?;
    inner.flush().map_err(|e| invalid("write", e))?;
    let file = inner.into_inner().map_err(|e| invalid("write", e.to_string()))?;
    file.sync_all().map_err(|e| invalid("write", e))?;
    Ok(written)
}

/// Writes `items` to `path` through `<path>.part` and a rename; never replaces an existing file.
pub fn write(path: &Path, items: &[Item]) -> Result<Vec<Written>> {
    if path.exists() {
        return Err(invalid("write", format!("{} exists", path.display())));
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    // a `.part` already there is another writer's: fail without touching it
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(|e| invalid("create", format!("{}: {e}", part.display())))?;
    let result = write_part(file, items).and_then(|written| {
        std::fs::rename(&part, path).map_err(|e| invalid("write", format!("{}: {e}", path.display())))?;
        Ok(written)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// The length, CRC and first bytes of the file at `path`, read the way `write` reads it.
fn fingerprint(item: &Item) -> Result<Written> {
    let mut source = File::open(&item.path).map_err(|e| invalid("read", format!("{}: {e}", item.path.display())))?;
    let (mut state, mut len, mut head) = (!0u32, 0u64, Vec::new());
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let n = source.read(&mut buffer).map_err(|e| invalid("read", format!("{}: {e}", item.path.display())))?;
        if n == 0 {
            break;
        }
        state = crc_update(state, &buffer[..n]);
        len += n as u64;
        if head.len() < HEAD {
            let take = n.min(HEAD - head.len());
            head.extend_from_slice(&buffer[..take]);
        }
    }
    Ok(Written { name: item.name.clone(), len, crc: !state, head })
}

/// Re-reads entry `name` of `archive` and reports whether its bytes have `len` and `crc`.
fn entry_holds(archive: &mut ZipArchive<File>, name: &str, len: u64, crc: u32) -> bool {
    let Ok(mut entry) = archive.by_name(name) else {
        return false;
    };
    if entry.size() != len || entry.crc32() != crc {
        return false;
    }
    let (mut state, mut read) = (!0u32, 0u64);
    let mut buffer = vec![0u8; CHUNK];
    loop {
        match entry.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                state = crc_update(state, &buffer[..n]);
                read += n as u64;
            }
            Err(_) => return false,
        }
    }
    read == len && !state == crc
}

/// For each item, the first of `zips` that holds the same bytes under the same name, re-read clean; `accept(zip, i)` can refuse one.
pub fn find_held(zips: &[PathBuf], items: &[Item], accept: &dyn Fn(&Path, usize) -> bool) -> Vec<Option<(PathBuf, Written)>> {
    let mut held: Vec<Option<(PathBuf, Written)>> = vec![None; items.len()];
    for zip in zips {
        let Ok(file) = File::open(zip) else {
            continue;
        };
        let Ok(mut archive) = ZipArchive::new(file) else {
            continue;
        };
        for (i, item) in items.iter().enumerate() {
            if held[i].is_some() {
                continue;
            }
            let Some(size) = archive.by_name(&item.name).ok().map(|e| e.size()) else {
                continue;
            };
            if !std::fs::metadata(&item.path).is_ok_and(|m| m.len() == size) || !accept(zip, i) {
                continue;
            }
            let Ok(print) = fingerprint(item) else {
                continue;
            };
            if entry_holds(&mut archive, &item.name, print.len, print.crc) {
                held[i] = Some((zip.clone(), print));
            }
        }
    }
    held
}

/// Re-opens the zip and checks every entry's stored size and CRC and the bytes read back against `written`.
pub fn verify(path: &Path, written: &[Written]) -> Result<()> {
    let file = File::open(path).map_err(|e| invalid("check", format!("{}: {e}", path.display())))?;
    let mut archive = ZipArchive::new(file).map_err(|e| invalid("check", e))?;
    if archive.len() != written.len() {
        return Err(invalid("check", format!("{} entries, expected {}", archive.len(), written.len())));
    }
    let mut buffer = vec![0u8; CHUNK];
    for expected in written {
        let mut entry = archive
            .by_name(&expected.name)
            .map_err(|e| invalid("check", format!("{}: {e}", expected.name)))?;
        if entry.size() != expected.len || entry.crc32() != expected.crc {
            return Err(invalid("check", format!("{}: stored size or CRC differs", expected.name)));
        }
        let (mut state, mut len) = (!0u32, 0u64);
        loop {
            let n = entry
                .read(&mut buffer)
                .map_err(|e| invalid("check", format!("{}: {e}", expected.name)))?;
            if n == 0 {
                break;
            }
            state = crc_update(state, &buffer[..n]);
            len += n as u64;
        }
        if len != expected.len || !state != expected.crc {
            return Err(invalid("check", format!("{}: content differs", expected.name)));
        }
    }
    Ok(())
}

/// One entry as text, at most `limit` bytes (a longer one ends with a marker line).
pub fn read(path: &Path, entry: &str, limit: u64) -> Result<String> {
    let file = File::open(path).map_err(|e| invalid("read", format!("{}: {e}", path.display())))?;
    let mut archive = ZipArchive::new(file).map_err(|e| invalid("read", format!("{}: {e}", path.display())))?;
    let entry = archive.by_name(entry).map_err(|e| invalid("read", format!("{entry}: {e}")))?;
    let truncated = entry.size() > limit;
    let mut bytes = Vec::new();
    entry.take(limit).read_to_end(&mut bytes).map_err(|e| invalid("read", e))?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        text.push_str("\n[truncated]\n");
    }
    Ok(text)
}

/// The entry names of a zip, in stored order.
pub fn names(path: &Path) -> Result<Vec<String>> {
    let file = File::open(path).map_err(|e| invalid("read", format!("{}: {e}", path.display())))?;
    let archive = ZipArchive::new(file).map_err(|e| invalid("read", format!("{}: {e}", path.display())))?;
    Ok(archive.file_names().map(str::to_string).collect())
}
