use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use globset::GlobBuilder;

use super::super::{Keys, RecallIndex, RecallKind, RecallRow};
use crate::git::runner::relative;
use crate::memory::store::{Trust, VerifyState};
use crate::memory::{MemoryError, Result};

fn invalid(error: impl std::fmt::Display) -> MemoryError {
    MemoryError::Invalid(format!("markdown source: {error}"))
}

/// The anchor of a heading: lower-case words joined with `-`, `section` when nothing is left.
#[allow(dead_code)] // stub: 47-02b calls it, 47-06a uses it
pub(crate) fn section_slug(heading: &str) -> String {
    let _ = heading;
    unimplemented!("47-02b: section_slug")
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    lines
        .take_while(|line| line.trim() != "---")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == key).then(|| value.trim().trim_matches(['\'', '"']))
        })
}

fn summary(text: &str, path: &str) -> String {
    let description =
        field(text, "description").filter(|s| !s.is_empty() && !matches!(*s, "|" | ">"));
    let heading = text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix('#')?.trim_start_matches('#');
        rest.starts_with(' ').then(|| rest.trim())
    });
    description
        .or(heading)
        .unwrap_or(path)
        .chars()
        .take(200)
        .collect()
}

fn superseded(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let start = line
                .as_bytes()
                .windows("superseded by".len())
                .position(|word| word.eq_ignore_ascii_case(b"superseded by"))?;
            Some(&line[start + "superseded by".len()..])
        })
        .flat_map(|line| {
            let links: Vec<String> = line
                .split("](")
                .skip(1)
                .filter_map(|part| {
                    part.split_once(')')
                        .map(|(link, _)| link.trim().to_string())
                })
                .collect();
            if links.is_empty() {
                vec![line.trim().trim_matches([':', '*', ' ']).to_string()]
            } else {
                links
            }
        })
        .filter(|link| !link.is_empty())
        .collect()
}

/// A file or folder that cannot be read is named in the report; the rest is still indexed.
fn skip(skipped: &mut Vec<String>, path: &Path, root: &Path, reason: impl std::fmt::Display) {
    let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
    skipped.push(format!("{name}: {reason}"));
}

fn walk(root: &Path, path: &Path, files: &mut BTreeSet<PathBuf>, skipped: &mut Vec<String>) -> Result<()> {
    let relative_path = path.strip_prefix(root).map_err(invalid)?;
    if relative_path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        matches!(
            name.as_ref(),
            ".git" | "target" | "node_modules" | ".scratch"
        ) || name.starts_with(".env")
    }) {
        return Ok(());
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            skip(skipped, path, root, error);
            return Ok(());
        }
    };
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let (Ok(inside), Ok(base)) = (path.canonicalize(), root.canonicalize()) else {
        skip(skipped, path, root, "cannot resolve the path");
        return Ok(());
    };
    if !inside.starts_with(base) {
        return Ok(());
    }
    if metadata.is_file() {
        if path.extension().is_some_and(|s| s == "md") {
            files.insert(path.strip_prefix(root).map_err(invalid)?.to_path_buf());
        }
    } else if metadata.is_dir() {
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => walk(root, &entry.path(), files, skipped)?,
                        Err(error) => skip(skipped, path, root, error),
                    }
                }
            }
            Err(error) => skip(skipped, path, root, error),
        }
    }
    Ok(())
}

fn files(root: &Path, patterns: &[String], skipped: &mut Vec<String>) -> Result<BTreeSet<PathBuf>> {
    let mut matched = BTreeSet::new();
    for pattern in patterns {
        if !relative(pattern) {
            return Err(invalid(format!("glob must stay under root: {pattern}")));
        }
        let matcher = GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(invalid)?
            .compile_matcher();
        let prefix: PathBuf = pattern
            .split('/')
            .take_while(|part| !part.contains(['*', '?', '[', '{']))
            .collect();
        let mut candidates = BTreeSet::new();
        walk(root, &root.join(prefix), &mut candidates, skipped)?;
        matched.extend(candidates.into_iter().filter(|path| matcher.is_match(path)));
    }
    Ok(matched)
}

pub(super) fn index(
    index: &RecallIndex,
    root: &Path,
    patterns: &[String],
    full: bool,
) -> Result<(usize, Vec<String>)> {
    index.db.flush()?;
    let previous: BTreeMap<String, RecallRow> = index.db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT id, at, line, body, keys_path, keys_meta, valid_to FROM recall_rows WHERE source_ref LIKE 'md:%'")?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let at = r.get(1)?;
            Ok((id.clone(), RecallRow {
                source_ref: id.clone(), id, kind: RecallKind::Memory, at,
                line: r.get(2)?, body: r.get(3)?, keys: Keys { path: r.get(4)?, meta: r.get(5)?, ..Keys::default() },
                valid_from: Some(at), valid_to: r.get(6)?, trust: Trust::Harness, verify: VerifyState::Unchecked,
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })?;
    let mut live = BTreeSet::new();
    let mut count = 0;
    let mut skipped = Vec::new();
    for path in files(root, patterns, &mut skipped)? {
        let file = root.join(&path);
        let path = path.to_string_lossy().replace('\\', "/");
        let id = format!("md:{path}");
        // A file that cannot be read is skipped and named; its earlier row, if any, stays.
        let read = std::fs::metadata(&file).and_then(|m| m.modified()).and_then(|t| {
            let at = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64);
            std::fs::read_to_string(&file).map(|body| (at, body))
        });
        let (at, body) = match read {
            Ok(read) => read,
            Err(error) => {
                skipped.push(format!("{path}: {error}"));
                live.insert(id);
                continue;
            }
        };
        let links = superseded(&body);
        let mut meta = format!("{} md", super::date_keys(at));
        for link in &links {
            meta.push_str(&format!(" superseded:{link}"));
        }
        if !links.is_empty() {
            meta.push_str(" status:superseded");
        }
        let row = RecallRow {
            id: id.clone(),
            kind: RecallKind::Memory,
            at,
            line: summary(&body, &path),
            body,
            keys: Keys {
                path,
                meta,
                ..Keys::default()
            },
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: id.clone(),
            valid_from: Some(at),
            valid_to: (!links.is_empty()).then_some(at),
        };
        if full || previous.get(&id) != Some(&row) {
            index.upsert(&row)?;
            count += 1;
        }
        live.insert(id);
    }
    for id in previous.keys().filter(|id| !live.contains(*id)) {
        index.remove(id)?;
    }
    Ok((count, skipped))
}

pub(super) fn stale(root: &Path, changes: &BTreeMap<String, i64>) -> Vec<String> {
    changes
        .iter()
        .filter_map(|(path, changed)| {
            if !relative(path)
                || !path.ends_with(".md")
                || path.split('/').any(|part| part.starts_with(".env"))
            {
                return None;
            }
            let file = root.join(path);
            if std::fs::symlink_metadata(&file)
                .ok()?
                .file_type()
                .is_symlink()
            {
                return None;
            }
            let canonical = file.canonicalize().ok()?;
            if !canonical.starts_with(root.canonicalize().ok()?) {
                return None;
            }
            let text = std::fs::read_to_string(file).ok()?;
            let stamp = field(&text, "modified")?;
            let stale = if let Ok(date) = chrono::DateTime::parse_from_rfc3339(stamp) {
                *changed > date.timestamp_millis()
            } else {
                let date = chrono::NaiveDate::parse_from_str(stamp, "%Y-%m-%d").ok()?;
                let changed = chrono::DateTime::from_timestamp_millis(*changed)?;
                changed.date_naive() > date
            };
            stale.then(|| format!("md:{path}"))
        })
        .collect()
}
