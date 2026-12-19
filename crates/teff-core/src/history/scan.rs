//! Reads commits into the `h_*` tables, newest first.

use std::collections::{HashMap, HashSet};

use rusqlite::{OptionalExtension, params};
use teff_store::now_ms;

use crate::git::runner::{LOG_FORMAT, LOG_PAGE};
use crate::index::parse_cache::{EXTRACTOR_VERSION, Extraction};
use crate::index::{CodeIndex, Lang, Result, facts};

use super::watch::git_dir;

/// One step of the background read, or everything known about one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want<'a> {
    /// The next batch; waits while a turn runs.
    Step,
    Path(&'a str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Commits added by this call.
    pub commits: usize,
    /// The first full read has reached the root commit.
    pub done: bool,
}

const KEY_WATERMARK: &str = "watermark";
const KEY_SKIP: &str = "skip";
const KEY_COMPLETE: &str = "complete";
const KEY_STATUS: &str = "status";
/// The head the range being paged ends at; empty between ranges.
const KEY_TARGET: &str = "target";

/// Blobs parsed in one step when they had no stored facts.
const BLOB_BUDGET: usize = 200;

/// The changed files of each new commit, as `(sha, [(path, blob)])`.
type Provenance = Vec<(String, Vec<(String, String)>)>;

struct LogFile {
    path: String,
    old_path: Option<String>,
    kind: &'static str,
    old_blob: Option<String>,
    new_blob: Option<String>,
    added: i64,
    removed: i64,
}

struct LogCommit {
    sha: String,
    parents: String,
    at: i64,
    subject: String,
    files: Vec<LogFile>,
}

struct PreparedFile {
    path: String,
    kind: &'static str,
    old_path: Option<String>,
    old_blob: Option<String>,
    new_blob: Option<String>,
    added: i64,
    removed: i64,
    symbols: Vec<(String, String, String)>,
}

struct PreparedCommit {
    sha: String,
    parents: String,
    at: i64,
    subject: String,
    files: Vec<PreparedFile>,
}

// [SOT:history:scan] Adds commits to the history tables.
pub fn scan(index: &CodeIndex, want: Want<'_>) -> Result<ScanReport> {
    if matches!(want, Want::Step) && index.gate().busy() {
        return Ok(ScanReport {
            commits: 0,
            done: is_complete(index)?,
        });
    }
    let Some(dir) = git_dir(index.root()) else {
        return empty_with_status(index, "not a git repository");
    };
    if dir.join("shallow").exists() {
        return empty_with_status(index, "shallow clone");
    }
    let Some(head) = head_of(index) else {
        return empty_with_status(index, "no commits yet");
    };
    let (complete, mut skip, watermark) = read_state(index)?;
    let pinned = state_value(index, KEY_TARGET)?.filter(|sha| is_commit_id(sha));
    let target = pinned.clone().unwrap_or_else(|| head.clone());
    let range = match (complete, watermark.as_deref()) {
        (true, Some(from)) if is_commit_id(from) => format!("{from}..{target}"),
        _ => target.clone(),
    };
    let stored = stored_shas(index)?;
    // Pages with nothing new are passed over, so a step that is not the last always adds commits.
    let (commits, page_len) = loop {
        let Some(mut page) = log_page(index, &range, skip) else {
            if pinned.is_some() {
                forget_range(index)?;
            }
            return empty_with_status(index, "the history could not be read");
        };
        let page_len = page.len();
        page.retain(|commit| !stored.contains(&commit.sha));
        if !page.is_empty() || page_len < LOG_PAGE as usize {
            break (page, page_len);
        }
        skip += page_len as u32;
    };
    let mut budget = BLOB_BUDGET;
    let mut new_rows: Vec<PreparedCommit> = Vec::new();
    for commit in commits {
        let mut files = Vec::new();
        for file in commit.files {
            let old_path_for_lang = file.old_path.clone().unwrap_or_else(|| file.path.clone());
            let old_facts = match &file.old_blob {
                Some(blob) => blob_facts(index, blob, &old_path_for_lang, &mut budget)?,
                None => None,
            };
            let new_facts = match &file.new_blob {
                Some(blob) => blob_facts(index, blob, &file.path, &mut budget)?,
                None => None,
            };
            // A side that has a blob of a known language but no facts is not an empty file.
            let unread = (file.old_blob.is_some() && old_facts.is_none() && Lang::from_path(&old_path_for_lang).is_some())
                || (file.new_blob.is_some() && new_facts.is_none() && Lang::from_path(&file.path).is_some());
            let symbols = if unread {
                Vec::new()
            } else {
                compare_symbols(old_facts.as_ref(), new_facts.as_ref())
            };
            files.push(PreparedFile {
                path: file.path,
                kind: file.kind,
                old_path: file.old_path,
                old_blob: file.old_blob,
                new_blob: file.new_blob,
                added: file.added,
                removed: file.removed,
                symbols,
            });
        }
        new_rows.push(PreparedCommit {
            sha: commit.sha,
            parents: commit.parents,
            at: commit.at,
            subject: commit.subject,
            files,
        });
    }
    let added = new_rows.len();
    // The watermark moves only when the whole range is stored; until then its end stays pinned.
    let exhausted = page_len < LOG_PAGE as usize;
    let caught_up = exhausted && target == head;
    let (new_skip, new_complete, new_watermark, new_target) = if exhausted {
        (0u32, true, Some(target), String::new())
    } else {
        (skip + page_len as u32, complete, watermark, target)
    };
    let provenance: Provenance = new_rows
        .iter()
        .map(|c| {
            let files = c
                .files
                .iter()
                .filter_map(|f| f.new_blob.as_ref().map(|b| (f.path.clone(), b.clone())))
                .collect();
            (c.sha.clone(), files)
        })
        .collect();
    let view = index.view();
    let watermark_written = new_watermark.clone();
    index.db().write(move |tx| {
        for commit in &new_rows {
            let changed = tx.execute(
                "INSERT OR IGNORE INTO h_commits (sha, parents, at, subject, files) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    &commit.sha,
                    &commit.parents,
                    commit.at,
                    &commit.subject,
                    commit.files.len() as i64
                ],
            )?;
            if changed == 0 {
                continue;
            }
            for file in &commit.files {
                tx.execute(
                    "INSERT OR REPLACE INTO h_files (sha, path, kind, old_path, old_blob, new_blob, added, removed)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        &commit.sha,
                        &file.path,
                        file.kind,
                        &file.old_path,
                        &file.old_blob,
                        &file.new_blob,
                        file.added,
                        file.removed
                    ],
                )?;
                for (qualified, kind, change) in &file.symbols {
                    tx.execute(
                        "INSERT OR IGNORE INTO h_symbols (sha, path, qualified, kind, change) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![&commit.sha, &file.path, qualified, kind, change],
                    )?;
                }
            }
        }
        put_state(tx, KEY_SKIP, &new_skip.to_string())?;
        put_state(tx, KEY_COMPLETE, if new_complete { "1" } else { "0" })?;
        put_state(tx, KEY_TARGET, &new_target)?;
        if let Some(watermark) = &watermark_written {
            put_state(tx, KEY_WATERMARK, watermark)?;
        }
        changes_with(tx, view)?;
        Ok(())
    })?;
    if let Some(memory) = index.memory() {
        for (sha, files) in &provenance {
            if !files.is_empty() {
                let _ = crate::provenance::match_commit(memory, sha, files);
            }
        }
    }
    Ok(ScanReport {
        commits: added,
        done: caught_up,
    })
}

/// One page of the log of `range`, `None` when git cannot read it.
fn log_page(index: &CodeIndex, range: &str, skip: u32) -> Option<Vec<LogCommit>> {
    let mut args: Vec<String> = [
        "log",
        "--no-ext-diff",
        "--no-textconv",
        "--raw",
        "--numstat",
        "-M",
        "-z",
        "--no-abbrev",
        LOG_FORMAT,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(format!("--max-count={LOG_PAGE}"));
    if skip > 0 {
        args.push(format!("--skip={skip}"));
    }
    args.push(range.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = crate::memory::dig::git_output(index.root(), &refs).ok()?;
    Some(parse_log(&output))
}

/// Drops a paged range git can no longer read, so the next step starts it again.
fn forget_range(index: &CodeIndex) -> Result<()> {
    index.db().write(|tx| {
        put_state(tx, KEY_SKIP, "0")?;
        put_state(tx, KEY_TARGET, "")?;
        Ok(())
    })?;
    Ok(())
}

fn state_value(index: &CodeIndex, key: &'static str) -> Result<Option<String>> {
    Ok(index.db().read(|c| {
        Ok(c.query_row("SELECT value FROM h_state WHERE key = ?1", params![key], |r| r.get(0))
            .optional()?)
    })?)
}

/// Pairs of files that changed together among the last 500 scanned commits.
fn changes_with(tx: &rusqlite::Transaction, view: i64) -> teff_store::Result<()> {
    let shas: Vec<String> = {
        let mut stmt = tx.prepare("SELECT sha FROM h_commits ORDER BY at DESC LIMIT 500")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut pairs: HashMap<(String, String), usize> = HashMap::new();
    for sha in shas {
        let paths: Vec<String> = {
            let mut stmt = tx.prepare("SELECT path FROM h_files WHERE sha = ?1")?;
            let rows = stmt.query_map([&sha], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if paths.len() > 40 {
            continue;
        }
        for path in &paths {
            *counts.entry(path.clone()).or_default() += 1;
        }
        for (i, a) in paths.iter().enumerate() {
            for b in &paths[i + 1..] {
                let key = if a < b {
                    (a.clone(), b.clone())
                } else {
                    (b.clone(), a.clone())
                };
                *pairs.entry(key).or_default() += 1;
            }
        }
    }
    // [SOT:history:changes-with] Two files in 3 of 500 commits and 30% of the rarer one's commits.
    tx.execute(
        "DELETE FROM edges WHERE view = ?1 AND rel = 'changes-with' AND origin = 'inferred'",
        params![view],
    )?;
    for ((a, b), together) in pairs {
        if together < 3 {
            continue;
        }
        let rarer = counts[&a].min(counts[&b]);
        if rarer == 0 || together * 100 < 30 * rarer {
            continue;
        }
        tx.execute(
            "INSERT OR IGNORE INTO edges (view, caller, rel, callee, origin) VALUES (?1, ?2, 'changes-with', ?3, 'inferred')",
            params![view, format!("f:{a}"), format!("f:{b}")],
        )?;
    }
    Ok(())
}

fn empty_with_status(index: &CodeIndex, status: &str) -> Result<ScanReport> {
    let status = status.to_string();
    let _ = index.db().write(move |tx| {
        put_state(tx, KEY_STATUS, &status)?;
        Ok(())
    });
    Ok(ScanReport {
        commits: 0,
        done: true,
    })
}

fn is_commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn head_of(index: &CodeIndex) -> Option<String> {
    let out = crate::memory::dig::git_output(index.root(), &["rev-parse", "--verify", "HEAD"]).ok()?;
    let head = out.trim().to_string();
    (!head.is_empty()).then_some(head)
}

fn read_state(index: &CodeIndex) -> Result<(bool, u32, Option<String>)> {
    let done = is_complete(index)?;
    let values = index.db().read(|c| {
        let skip: Option<String> = c
            .query_row("SELECT value FROM h_state WHERE key = ?1", params![KEY_SKIP], |r| r.get(0))
            .optional()?;
        let watermark: Option<String> = c
            .query_row("SELECT value FROM h_state WHERE key = ?1", params![KEY_WATERMARK], |r| r.get(0))
            .optional()?;
        Ok((skip, watermark))
    })?;
    let skip = values.0.and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    Ok((done, skip, values.1))
}

fn is_complete(index: &CodeIndex) -> Result<bool> {
    let done: Option<String> = index.db().read(|c| {
        Ok(c.query_row("SELECT value FROM h_state WHERE key = ?1", params![KEY_COMPLETE], |r| r.get(0))
            .optional()?)
    })?;
    Ok(done.as_deref() == Some("1"))
}

fn put_state(tx: &rusqlite::Transaction, key: &str, value: &str) -> teff_store::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO h_state (key, value) VALUES (?1, ?2)",
        params![key, value],
    )?;
    Ok(())
}

fn stored_shas(index: &CodeIndex) -> Result<HashSet<String>> {
    Ok(index.db().read(|c| {
        let mut stmt = c.prepare("SELECT sha FROM h_commits")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    })?)
}

fn has_facts(index: &CodeIndex, blob: &str) -> Result<bool> {
    let blob = blob.to_string();
    Ok(index.db().read(move |c| {
        Ok(c.query_row(
            "SELECT 1 FROM facts WHERE blob = ?1 AND version = ?2",
            params![blob, EXTRACTOR_VERSION],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
    })?)
}

fn blob_facts(index: &CodeIndex, blob: &str, path: &str, budget: &mut usize) -> Result<Option<Extraction>> {
    if has_facts(index, blob)? {
        return crate::index::facts_of(index, blob);
    }
    let Some(lang) = Lang::from_path(path) else {
        return Ok(None);
    };
    if *budget == 0 {
        return Ok(None);
    }
    let Ok(text) = crate::memory::dig::git_output(index.root(), &["cat-file", "blob", blob]) else {
        return Ok(None);
    };
    *budget -= 1;
    let extraction = Extraction::of(&text, lang);
    let bytes = facts::encode(&extraction);
    let (blob, lang_name, at) = (blob.to_string(), lang.as_str().to_string(), now_ms());
    index.db().write(move |tx| {
        tx.execute(
            "INSERT OR REPLACE INTO facts (blob, version, lang, facts, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![blob, EXTRACTOR_VERSION, lang_name, bytes, at],
        )?;
        Ok(())
    })?;
    Ok(Some(extraction))
}

type SymbolMap = HashMap<(String, String), String>;

fn symbol_map(extraction: &Extraction) -> SymbolMap {
    extraction
        .0
        .facts
        .symbols
        .iter()
        .map(|s| ((s.qualified.clone(), s.kind.as_str().to_string()), s.body_hash.clone()))
        .collect()
}

fn compare_symbols(old: Option<&Extraction>, new: Option<&Extraction>) -> Vec<(String, String, String)> {
    let old = old.map(symbol_map).unwrap_or_default();
    let new = new.map(symbol_map).unwrap_or_default();
    let mut out = Vec::new();
    for (key, hash) in &new {
        let change = match old.get(key) {
            None => "added",
            Some(previous) if previous != hash => "changed",
            Some(_) => continue,
        };
        out.push((key.0.clone(), key.1.clone(), change.to_string()));
    }
    for key in old.keys() {
        if !new.contains_key(key) {
            out.push((key.0.clone(), key.1.clone(), "removed".to_string()));
        }
    }
    out
}

fn parse_log(output: &str) -> Vec<LogCommit> {
    let mut commits = Vec::new();
    for record in output.split('\x01').skip(1) {
        let Some((sha, rest)) = record.split_once('\0') else {
            continue;
        };
        let Some((parents, rest)) = rest.split_once('\0') else {
            continue;
        };
        let Some((at, rest)) = rest.split_once('\0') else {
            continue;
        };
        let Ok(at) = at.parse::<i64>() else {
            continue;
        };
        let Some(at) = at.checked_mul(1000) else {
            continue;
        };
        let end = rest.find(['\0', '\n']).unwrap_or(rest.len());
        let subject = rest[..end].to_string();
        let tail = rest[end..].trim_start_matches(['\0', '\n', '\r']);
        let files = parse_files(tail);
        commits.push(LogCommit {
            sha: sha.to_string(),
            parents: parents.to_string(),
            at,
            subject,
            files,
        });
    }
    commits
}

fn parse_files(tail: &str) -> Vec<LogFile> {
    struct Raw {
        path: String,
        old_path: Option<String>,
        kind: &'static str,
        old_blob: Option<String>,
        new_blob: Option<String>,
    }
    let tokens: Vec<&str> = tail
        .split('\0')
        .map(|t| t.trim_start_matches(['\n', '\r']))
        .filter(|t| !t.is_empty())
        .collect();
    let mut raw: Vec<Raw> = Vec::new();
    let mut counts: HashMap<String, (i64, i64)> = HashMap::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        if token.starts_with(':') {
            let fields: Vec<&str> = token.split_whitespace().collect();
            if fields.len() < 5 {
                i += 1;
                continue;
            }
            let (old_sha, new_sha, status) = (fields[2], fields[3], fields[4]);
            let letter = status.chars().next().unwrap_or('M');
            let (path, old_path) = if matches!(letter, 'R' | 'C') {
                let old = tokens.get(i + 1).copied().unwrap_or("");
                let new = tokens.get(i + 2).copied().unwrap_or("");
                i += 3;
                (new.to_string(), (letter == 'R').then(|| old.to_string()))
            } else {
                let path = tokens.get(i + 1).copied().unwrap_or("").to_string();
                i += 2;
                (path, None)
            };
            let kind = match letter {
                'A' => "added",
                'D' => "deleted",
                'R' => "renamed",
                'C' => "added",
                _ => "modified",
            };
            let zero = |s: &str| s.bytes().all(|b| b == b'0');
            let old_blob = (!zero(old_sha) && !matches!(letter, 'A' | 'C')).then(|| old_sha.to_string());
            let new_blob = (!zero(new_sha) && letter != 'D').then(|| new_sha.to_string());
            raw.push(Raw {
                path,
                old_path,
                kind,
                old_blob,
                new_blob,
            });
        } else if token.contains('\t') {
            let mut cols = token.splitn(3, '\t');
            let added = cols.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
            let removed = cols.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
            let third = cols.next().unwrap_or("");
            if third.is_empty() {
                let new = tokens.get(i + 2).copied().unwrap_or("");
                counts.insert(new.to_string(), (added, removed));
                i += 3;
            } else {
                counts.insert(third.to_string(), (added, removed));
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    raw.into_iter()
        .map(|r| {
            let (added, removed) = counts.get(&r.path).copied().unwrap_or((0, 0));
            LogFile {
                path: r.path,
                old_path: r.old_path,
                kind: r.kind,
                old_blob: r.old_blob,
                new_blob: r.new_blob,
                added,
                removed,
            }
        })
        .collect()
}
