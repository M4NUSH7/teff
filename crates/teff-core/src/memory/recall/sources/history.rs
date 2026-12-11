//! Decision records, numbered learnings and run records as recall rows (47-01).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::super::{Keys, RecallIndex, RecallKind, RecallRow};
use crate::git::runner::relative;
use crate::memory::Result;
use crate::memory::store::{Trust, VerifyState};

/// Where a project keeps its history, relative to the project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRoots {
    pub adr_dirs: Vec<String>,
    pub learnings: String,
    pub runs: String,
}

impl HistoryRoots {
    /// The configured decision folder first, then the usual ones.
    pub fn for_project(adr_dir: &str) -> Self {
        let mut adr_dirs: Vec<String> = Vec::new();
        for dir in [adr_dir, ".memory/decisions", "docs/decisions", "docs/adr"] {
            if !dir.is_empty() && !adr_dirs.iter().any(|seen| seen == dir) {
                adr_dirs.push(dir.to_string());
            }
        }
        Self {
            adr_dirs,
            learnings: ".memory/learnings.md".into(),
            runs: ".memory/runs".into(),
        }
    }
}

/// What one history pass wrote and what it could not read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryReport {
    pub rows: usize,
    pub skipped: Vec<String>,
}

/// The file's modification time in milliseconds and its text.
fn read(file: &Path) -> std::io::Result<(i64, String)> {
    let modified = std::fs::metadata(file)?.modified()?;
    let at = modified
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64);
    Ok((at, std::fs::read_to_string(file)?))
}

/// Whether the path is a symlink, which no source reads.
fn symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn skip(skipped: &mut Vec<String>, path: &Path, root: &Path, reason: impl std::fmt::Display) {
    let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
    skipped.push(format!("{name}: {reason}"));
}

/// Collects the `.md` files under `path`, relative to `root`; unreadable paths are named.
fn walk(root: &Path, path: &Path, files: &mut BTreeSet<PathBuf>, skipped: &mut Vec<String>) {
    let Ok(relative_path) = path.strip_prefix(root) else { return };
    if relative_path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        matches!(name.as_ref(), ".git" | "target" | "node_modules" | ".scratch")
            || name.starts_with(".env")
    }) {
        return;
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            skip(skipped, path, root, error);
            return;
        }
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    let (Ok(inside), Ok(base)) = (path.canonicalize(), root.canonicalize()) else {
        skip(skipped, path, root, "cannot resolve the path");
        return;
    };
    if !inside.starts_with(base) {
        return;
    }
    if metadata.is_file() {
        if path.extension().is_some_and(|s| s == "md")
            && let Ok(file) = path.strip_prefix(root)
        {
            files.insert(file.to_path_buf());
        }
    } else if metadata.is_dir() {
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => walk(root, &entry.path(), files, skipped),
                        Err(error) => skip(skipped, path, root, error),
                    }
                }
            }
            Err(error) => skip(skipped, path, root, error),
        }
    }
}

/// The text of the first `# ` heading of `text`, at most 200 characters.
fn heading(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix('#')?.trim_start_matches('#');
        rest.starts_with(' ')
            .then(|| rest.trim().chars().take(200).collect::<String>())
    })
}

/// Whether the text says a record was superseded, case-insensitively.
fn superseded(text: &str) -> bool {
    text.lines().any(|line| {
        line.as_bytes()
            .windows("superseded by".len())
            .any(|word| word.eq_ignore_ascii_case(b"superseded by"))
    })
}

/// The `NNNN` number of an `NNNN-name.md` or `adr-NNNN-name.md` file.
fn adr_number(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("adr-").unwrap_or(name);
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    let tail = rest[digits..].strip_prefix(['-', '_'])?.as_bytes();
    // `2024-05-01-notes.md` is a dated note, not record 2024.
    let dated = digits == 4 && matches!(tail, [a, b, b'-' | b'_', c, d, ..] if [a, b, c, d].iter().all(|x| x.is_ascii_digit()));
    if !(1..=4).contains(&digits) || dated {
        return None;
    }
    rest[..digits].parse().ok()
}

/// The number and the text of a `N. text`, `N) text`, `- N. text` or `* N. text` line.
fn learning(line: &str) -> Option<(u32, &str)> {
    let rest = line.trim_start();
    let rest = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")).unwrap_or(rest);
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    let number: u32 = rest.get(..digits)?.parse().ok()?;
    let rest = &rest[digits..];
    let rest = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
    Some((number, rest.strip_prefix(' ')?.trim_end()))
}

/// The date, `md` and `tag` tokens every history row carries.
fn meta(at: i64, tag: &str) -> String {
    format!("{} md {tag}", super::date_keys(at))
}

fn write(
    index: &RecallIndex,
    previous: &BTreeMap<String, RecallRow>,
    live: &mut BTreeSet<String>,
    count: &mut usize,
    full: bool,
    row: RecallRow,
) -> Result<()> {
    if full || previous.get(&row.id) != Some(&row) {
        index.upsert(&row)?;
        *count += 1;
    }
    live.insert(row.id.clone());
    Ok(())
}

/// The rows of an earlier pass, keyed by id.
fn previous_rows(index: &RecallIndex) -> Result<BTreeMap<String, RecallRow>> {
    Ok(index.db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT id, kind, at, line, body, keys_path, keys_meta, valid_to FROM recall_rows
             WHERE id LIKE 'adr:%' OR id LIKE 'learn:%' OR id LIKE 'run:%'",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let at: i64 = r.get(2)?;
            Ok((
                id.clone(),
                RecallRow {
                    source_ref: id.clone(),
                    id,
                    kind: RecallKind::parse(&kind).unwrap_or(RecallKind::Memory),
                    at,
                    line: r.get(3)?,
                    body: r.get(4)?,
                    keys: Keys { path: r.get(5)?, meta: r.get(6)?, ..Keys::default() },
                    valid_from: Some(at),
                    valid_to: r.get(7)?,
                    trust: Trust::Harness,
                    verify: VerifyState::Unchecked,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })?)
}

// [SOT:mem:history] Indexes `adr:`, `learn:` and `run:` rows; a missing folder or file yields no rows.
pub fn index(index: &RecallIndex, root: &Path, roots: &HistoryRoots, full: bool) -> Result<HistoryReport> {
    index.db.flush()?;
    let previous = previous_rows(index)?;
    let mut report = HistoryReport::default();
    let mut live = BTreeSet::new();

    let mut taken = BTreeSet::new();
    for dir in roots.adr_dirs.iter().filter(|dir| relative(dir.as_str())) {
        let mut files = BTreeSet::new();
        walk(root, &root.join(dir), &mut files, &mut report.skipped);
        for path in files {
            let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string());
            let Some(number) = name.as_deref().and_then(adr_number) else { continue };
            if !taken.insert(number) {
                continue;
            }
            let id = format!("adr:{number:04}");
            let file = root.join(&path);
            let display = path.to_string_lossy().replace('\\', "/");
            let (at, body) = match read(&file) {
                Ok(read) => read,
                Err(error) => {
                    skip(&mut report.skipped, &file, root, error);
                    live.insert(id);
                    continue;
                }
            };
            let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let gone = superseded(&body);
            let mut meta = meta(at, "adr");
            if gone {
                meta.push_str(" status:superseded");
            }
            write(
                index,
                &previous,
                &mut live,
                &mut report.rows,
                full,
                RecallRow {
                    id: id.clone(),
                    kind: RecallKind::Decision,
                    at,
                    line: heading(&body).unwrap_or(stem),
                    body: body.chars().take(8_000).collect(),
                    keys: Keys { path: display, meta, ..Keys::default() },
                    trust: Trust::Harness,
                    verify: VerifyState::Unchecked,
                    source_ref: id,
                    valid_from: Some(at),
                    valid_to: gone.then_some(at),
                },
            )?;
        }
    }

    let learnings = roots.learnings.clone();
    if relative(&learnings) && !symlink(&root.join(&learnings)) {
        let file = root.join(&learnings);
        let mut seen = BTreeSet::new();
        match read(&file) {
            Ok((at, text)) => {
                for line in text.lines() {
                    let Some((number, lesson)) = learning(line) else { continue };
                    if !seen.insert(number) {
                        continue;
                    }
                    let id = format!("learn:{number}");
                    write(
                        index,
                        &previous,
                        &mut live,
                        &mut report.rows,
                        full,
                        RecallRow {
                            id: id.clone(),
                            kind: RecallKind::Memory,
                            at,
                            line: lesson.chars().take(200).collect(),
                            body: line.to_string(),
                            keys: Keys { path: learnings.clone(), meta: meta(at, "learn"), ..Keys::default() },
                            trust: Trust::Harness,
                            verify: VerifyState::Unchecked,
                            source_ref: id,
                            valid_from: Some(at),
                            valid_to: None,
                        },
                    )?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                skip(&mut report.skipped, &file, root, error);
                for id in previous.keys().filter(|id| id.starts_with("learn:")) {
                    live.insert(id.clone());
                }
            }
        }
    }

    let mut files = BTreeSet::new();
    if relative(&roots.runs) {
        walk(root, &root.join(&roots.runs), &mut files, &mut report.skipped);
    }
    for path in files {
        let display = path.to_string_lossy().replace('\\', "/");
        let id = format!("run:{display}");
        let file = root.join(&path);
        let (at, body) = match read(&file) {
            Ok(read) => read,
            Err(error) => {
                skip(&mut report.skipped, &file, root, error);
                live.insert(id);
                continue;
            }
        };
        let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        write(
            index,
            &previous,
            &mut live,
            &mut report.rows,
            full,
            RecallRow {
                id: id.clone(),
                kind: RecallKind::Summary,
                at,
                line: heading(&body).unwrap_or(name),
                body: body.chars().take(8_000).collect(),
                keys: Keys { path: display, meta: meta(at, "run"), ..Keys::default() },
                trust: Trust::Harness,
                verify: VerifyState::Unchecked,
                source_ref: id,
                valid_from: Some(at),
                valid_to: None,
            },
        )?;
    }

    for id in previous.keys().filter(|id| !live.contains(*id)) {
        index.remove(id)?;
    }
    Ok(report)
}
