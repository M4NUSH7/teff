//! Reading and rewriting `permissions.toml`: parse tolerance, comment-keeping edits, atomic write.

use std::io::Write;
use std::path::Path;

use chrono::NaiveDate;
use sha2::{Digest, Sha256};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

use super::store::{EntryState, LearnError};

pub(crate) const MAX_BYTES: u64 = 256 * 1024;
pub(crate) const MAX_ENTRIES: usize = 2000;
const SEEN_TTL_DAYS: i64 = 90;
const HEADER: &str = "# teff learned approvals. Delete an entry block to forget it. teff pins this file; after a manual edit run /permissions accept.\nversion = 1\n";

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub id: String,
    pub sig: String,
    pub general: Option<String>,
    pub class: String,
    pub state: EntryState,
    pub count: u32,
    pub last: String,
}

pub(crate) enum Op {
    Put(Record),
    Delete(String),
    Normalise,
}

pub(crate) enum Read {
    Absent,
    TooLarge,
    Text { hash: String, text: String },
}

pub(crate) struct Parsed {
    pub records: Vec<Record>,
    pub warnings: Vec<String>,
}

pub(crate) enum ParseFail {
    Syntax(String),
    TooMany,
}

/// First eight hex characters of the SHA-256 of the signature.
pub fn entry_id(sig: &str) -> String {
    sha256_hex(sig.as_bytes())[..8].to_string()
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn today() -> NaiveDate {
    chrono::Utc::now().date_naive()
}

fn class_from_sig(sig: &str) -> &'static str {
    if sig.starts_with("write:") || sig.starts_with("edit:") {
        "write_in"
    } else if sig.starts_with("delete:") {
        "delete_in"
    } else if sig.starts_with("read:") {
        "read_out"
    } else {
        "shell_safe"
    }
}

// [SOT:perm:learn-file] Read side: size cap, hash of the bytes, tolerant entry parse.
pub(crate) fn read(path: &Path) -> Result<Read, LearnError> {
    let io = |e: std::io::Error| LearnError::Io(format!("{}: {e}", path.display()));
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Read::Absent),
        Err(e) => return Err(io(e)),
    };
    if meta.len() > MAX_BYTES {
        return Ok(Read::TooLarge);
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Read::Absent),
        Err(e) => return Err(io(e)),
    };
    if bytes.len() as u64 > MAX_BYTES {
        return Ok(Read::TooLarge);
    }
    let hash = sha256_hex(&bytes);
    let text = String::from_utf8(bytes)
        .map_err(|_| LearnError::Parse(format!("{} is not UTF-8", path.display())))?;
    Ok(Read::Text { hash, text })
}

pub(crate) fn parse(text: &str) -> Result<Parsed, ParseFail> {
    let doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        ParseFail::Syntax(e.to_string().lines().next().unwrap_or("syntax error").to_string())
    })?;
    let mut out = Parsed { records: Vec::new(), warnings: Vec::new() };
    let Some(item) = doc.get("approval") else {
        return Ok(out);
    };
    let Some(aot) = item.as_array_of_tables() else {
        out.warnings.push("approval is not an array of tables; ignored".to_string());
        return Ok(out);
    };
    if aot.len() > MAX_ENTRIES {
        return Err(ParseFail::TooMany);
    }
    for (i, t) in aot.iter().enumerate() {
        match record_of(t) {
            Err(why) => out.warnings.push(format!("entry {} skipped: {why}", i + 1)),
            Ok(r) if out.records.iter().any(|o| o.id == r.id) => {
                out.warnings.push(format!("entry {} skipped: duplicate id", i + 1));
            }
            Ok(r) => out.records.push(r),
        }
    }
    Ok(out)
}

fn record_of(t: &Table) -> Result<Record, &'static str> {
    let sig = t.get("sig").and_then(Item::as_str).ok_or("missing sig")?;
    let state = t
        .get("state")
        .and_then(Item::as_str)
        .and_then(EntryState::parse)
        .ok_or("unknown state")?;
    if t.get("id").and_then(Item::as_str) != Some(entry_id(sig).as_str()) {
        return Err("id does not match sig");
    }
    Ok(Record {
        id: entry_id(sig),
        sig: sig.to_string(),
        general: t.get("general").and_then(Item::as_str).map(str::to_string),
        class: t
            .get("class")
            .and_then(Item::as_str)
            .unwrap_or_else(|| class_from_sig(sig))
            .to_string(),
        state,
        count: t
            .get("count")
            .and_then(Item::as_integer)
            .map_or(0, |n| n.clamp(0, i64::from(u32::MAX)) as u32),
        last: t.get("last").and_then(Item::as_str).unwrap_or("").to_string(),
    })
}

fn set(t: &mut Table, key: &str, v: Value) {
    match t.get_mut(key).and_then(Item::as_value_mut) {
        Some(slot) => {
            let decor = slot.decor().clone();
            *slot = v;
            *slot.decor_mut() = decor;
        }
        None => {
            t.insert(key, Item::Value(v));
        }
    }
}

fn table_of(r: &Record) -> Table {
    let mut t = Table::new();
    t.decor_mut().set_prefix("\n");
    set(&mut t, "id", Value::from(r.id.as_str()));
    set(&mut t, "sig", Value::from(r.sig.as_str()));
    if let Some(g) = &r.general {
        set(&mut t, "general", Value::from(g.as_str()));
    }
    set(&mut t, "class", Value::from(r.class.as_str()));
    set(&mut t, "state", Value::from(r.state.as_str()));
    set(&mut t, "count", Value::from(i64::from(r.count)));
    set(&mut t, "last", Value::from(r.last.as_str()));
    t
}

fn stale_seen(t: &Table, today: NaiveDate) -> bool {
    t.get("state").and_then(Item::as_str) == Some("seen")
        && t
            .get("last")
            .and_then(Item::as_str)
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .is_some_and(|d| (today - d).num_days() > SEEN_TTL_DAYS)
}

/// Applies `op` to the text with `toml_edit` (comments and order kept) and drops stale `seen` entries.
pub(crate) fn rewrite(text: Option<&str>, op: Op, today: NaiveDate) -> Result<String, String> {
    let mut doc: DocumentMut = text
        .unwrap_or(HEADER)
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    if doc.get("approval").is_none() {
        doc.insert("approval", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let aot = doc
        .get_mut("approval")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or("approval is not an array of tables")?;
    match op {
        Op::Put(r) => {
            let at = (0..aot.len())
                .find(|&i| aot.get(i).and_then(|t| t.get("id")).and_then(Item::as_str) == Some(&r.id));
            match at.and_then(|i| aot.get_mut(i)) {
                Some(t) => {
                    set(t, "sig", Value::from(r.sig.as_str()));
                    match &r.general {
                        Some(g) => set(t, "general", Value::from(g.as_str())),
                        None => {
                            t.remove("general");
                        }
                    }
                    set(t, "class", Value::from(r.class.as_str()));
                    set(t, "state", Value::from(r.state.as_str()));
                    set(t, "count", Value::from(i64::from(r.count)));
                    set(t, "last", Value::from(r.last.as_str()));
                }
                None => aot.push(table_of(&r)),
            }
        }
        Op::Delete(id) => {
            while let Some(i) = (0..aot.len())
                .find(|&i| aot.get(i).and_then(|t| t.get("id")).and_then(Item::as_str) == Some(&id))
            {
                aot.remove(i);
            }
        }
        Op::Normalise => {
            let mut seen: Vec<String> = Vec::new();
            let mut i = 0;
            while i < aot.len() {
                let keep = aot.get(i).and_then(|t| record_of(t).ok()).is_some_and(|r| {
                    let fresh = !seen.contains(&r.id);
                    seen.push(r.id);
                    fresh
                });
                if keep {
                    i += 1;
                } else {
                    aot.remove(i);
                }
            }
        }
    }
    let mut i = 0;
    while i < aot.len() {
        if aot.get(i).is_some_and(|t| stale_seen(t, today)) {
            aot.remove(i);
        } else {
            i += 1;
        }
    }
    if aot.len() > MAX_ENTRIES {
        return Err(format!("more than {MAX_ENTRIES} entries"));
    }
    if doc.get("version").is_none() {
        doc.insert("version", Item::Value(Value::from(1)));
    }
    Ok(doc.to_string())
}

// [SOT:perm:learn-file] Write side: temp file in the same folder, then rename over the original.
pub(crate) fn write_atomic(path: &Path, contents: &str) -> Result<(), LearnError> {
    let io = |e: std::io::Error| LearnError::Io(format!("{}: {e}", path.display()));
    let dir = path.parent().ok_or_else(|| LearnError::Io(format!("{}: no parent", path.display())))?;
    std::fs::create_dir_all(dir).map_err(io)?;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let tmp = std::path::PathBuf::from(tmp);
    let put = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    };
    put().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })
}
