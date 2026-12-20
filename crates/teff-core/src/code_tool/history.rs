//! Answers from the commit history: the changes of one thing and the hunks of one change.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::OptionalExtension;
use teff_store::Db;

use crate::index::CodeIndex;
use crate::links::{HeadLink, Rec};
use crate::memory::dig::git_output;

const PAGE: usize = 20;
const DIFF_LINES: usize = 120;
const DAY_MS: i64 = 86_400_000;

struct SymChange {
    qualified: String,
    change: String,
    path: String,
}

struct ChangeRow {
    sha: String,
    at: i64,
    subject: String,
    path: String,
    kind: String,
    old_path: Option<String>,
    new_blob: Option<String>,
    added: i64,
    removed: i64,
    symbols: Vec<SymChange>,
}

fn err<E: std::fmt::Display>(e: E) -> String {
    format!("history error: {e}")
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

fn date(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "-".into())
}

fn is_full_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalize_path(text: &str) -> String {
    text.strip_prefix("f:").unwrap_or(text).replace('\\', "/")
}

fn with_note(text: String, incomplete: bool) -> String {
    if incomplete {
        format!("{text}\nhistory is still being read")
    } else {
        text
    }
}

fn history_complete(db: &Db) -> bool {
    db.read(|c| {
        Ok(c.query_row("SELECT value FROM h_state WHERE key = 'complete'", [], |r| r.get::<_, String>(0)).optional()?.as_deref() == Some("1"))
    })
    .unwrap_or(false)
}

fn ensure_history(index: &CodeIndex, path: Option<&str>) -> bool {
    if history_complete(index.db()) {
        return false;
    }
    let want = match path {
        Some(p) => crate::history::Want::Path(p),
        None => crate::history::Want::Step,
    };
    let _ = crate::history::scan(index, want);
    !history_complete(index.db())
}

fn change_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChangeRow> {
    Ok(ChangeRow {
        sha: r.get(0)?,
        at: r.get(1)?,
        subject: r.get(2)?,
        path: r.get(3)?,
        kind: r.get(4)?,
        old_path: r.get(5)?,
        new_blob: r.get(6)?,
        added: r.get(7)?,
        removed: r.get(8)?,
        symbols: Vec::new(),
    })
}

fn file_rows(db: &Db, path: String) -> Result<Vec<ChangeRow>, String> {
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT f.sha, c.at, c.subject, f.path, f.kind, f.old_path, f.new_blob, f.added, f.removed
             FROM h_files f JOIN h_commits c ON c.sha = f.sha
             WHERE f.path = ?1",
        )?;
        let rows = stmt.query_map([&path], change_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .map_err(err)
}

fn file_row(db: &Db, sha: &str, path: &str) -> Result<Option<ChangeRow>, String> {
    let sha = sha.to_string();
    let path = path.to_string();
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT f.sha, c.at, c.subject, f.path, f.kind, f.old_path, f.new_blob, f.added, f.removed
             FROM h_files f JOIN h_commits c ON c.sha = f.sha
             WHERE f.sha = ?1 AND f.path = ?2",
            [&sha, &path],
            change_from_row,
        )
        .optional()?)
    })
    .map_err(err)
}

fn collect_file_changes(db: &Db, path: &str) -> Result<Vec<ChangeRow>, String> {
    let mut visited = BTreeSet::new();
    let mut queue = vec![path.to_string()];
    let mut rows = Vec::new();
    while let Some(current) = queue.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        for row in file_rows(db, current)? {
            if row.kind == "renamed"
                && let Some(old) = &row.old_path
                && !visited.contains(old)
            {
                queue.push(old.clone());
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

fn symbols_of(db: &Db, sha: &str, path: &str, only: Option<&str>) -> Result<Vec<SymChange>, String> {
    let sha = sha.to_string();
    let path = path.to_string();
    let only = only.map(str::to_string);
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT qualified, change, path FROM h_symbols WHERE sha = ?1 AND path = ?2
             ORDER BY qualified, change, path",
        )?;
        let rows = stmt.query_map([&sha, &path], |r| {
            Ok(SymChange {
                qualified: r.get(0)?,
                change: r.get(1)?,
                path: r.get(2)?,
            })
        })?;
        let mut v = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if let Some(only) = &only {
            v.retain(|s| s.qualified == *only);
        }
        Ok(v)
    })
    .map_err(err)
}

fn symbol_query(index: &CodeIndex, thing: &str) -> (String, Option<String>) {
    if let Some(id) = thing.strip_prefix("sym:")
        && let Ok(Some(sym)) = index.symbol(&crate::index::SymbolId(id.to_string()))
    {
        return (sym.qualified, Some(sym.kind.as_str().to_string()));
    }
    (thing.to_string(), None)
}

fn collect_symbol_changes(index: &CodeIndex, thing: &str) -> Result<Vec<ChangeRow>, String> {
    let db = index.db();
    let (qualified, kind) = symbol_query(index, thing);
    let q = qualified.clone();
    let pairs: Vec<(String, String)> = db
        .read(move |c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT s.sha, s.path FROM h_symbols s
                 JOIN h_files f ON f.sha = s.sha AND f.path = s.path
                 WHERE s.qualified = ?1 AND (?2 IS NULL OR s.kind = ?2)
                 ORDER BY s.sha, s.path",
            )?;
            let rows = stmt.query_map(rusqlite::params![q, kind], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(err)?;
    let mut rows = Vec::new();
    for (sha, path) in pairs {
        if let Some(mut row) = file_row(db, &sha, &path)? {
            row.symbols = symbols_of(db, &sha, &path, Some(&qualified))?;
            rows.push(row);
        }
    }
    Ok(rows)
}

fn is_file_thing(index: &CodeIndex, thing: &str) -> bool {
    if thing.starts_with("sym:") {
        return false;
    }
    let path = normalize_path(thing);
    if path.is_empty() {
        return false;
    }
    if index.root().join(&path).is_file() {
        return true;
    }
    index
        .db()
        .read(move |c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM h_files WHERE path = ?1 OR old_path = ?1)",
                [&path],
                |r| r.get::<_, i64>(0),
            )? != 0)
        })
        .unwrap_or(false)
}

fn render_row(index: &CodeIndex, row: &ChangeRow) -> Result<String, String> {
    let (reason, links) = reason_of(index, row)?;
    let mut parts = vec![format!("+{} -{}", row.added, row.removed)];
    if row.kind == "renamed"
        && let Some(old) = &row.old_path
    {
        parts.push(format!("renamed from {old}"));
    }
    if !row.symbols.is_empty() {
        for sym in row.symbols.iter().take(3) {
            parts.push(format!("{} {} {}", sym.qualified, sym.change, sym.path));
        }
        if row.symbols.len() > 3 {
            parts.push(format!("+{}", row.symbols.len() - 3));
        }
    }
    parts.push(reason);
    let rec = Rec {
        id: format!("commit:{}", short(&row.sha)),
        kind: row.kind.clone(),
        at: Some(row.at),
        summary: parts.join(" "),
        links,
        stale: false,
    };
    Ok(crate::links::header(&rec))
}

fn reason_of(index: &CodeIndex, row: &ChangeRow) -> Result<(String, Vec<HeadLink>), String> {
    let Some(memory) = index.memory() else {
        return Ok((format!("subject {}", row.subject), Vec::new()));
    };
    if let Some(blob) = row.new_blob.as_deref().filter(|b| !b.is_empty())
        && let Some(entry) = crate::provenance::of_blob(memory, blob).map_err(err)?
    {
        let links: Vec<HeadLink> = entry
            .links
            .iter()
            .filter(|link| link.from == entry.change.id)
            .map(|link| HeadLink {
                rel: Some(link.rel),
                id: link.to.clone(),
                inferred: matches!(link.origin, crate::links::Origin::Inferred(_)),
            })
            .collect();
        if !links.is_empty() {
            return Ok(("recorded".to_string(), links));
        }
    }
    let sha = row.sha.clone();
    let stored: Option<(String, String, String)> = memory
        .read(move |c| {
            Ok(c.query_row(
                "SELECT reason, cites, origin FROM reasons WHERE commit_sha = ?1",
                [&sha],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })
        .map_err(err)?;
    if let Some((reason, cites, origin)) = stored {
        let ids: Vec<String> = serde_json::from_str(&cites).unwrap_or_default();
        let text = if ids.is_empty() {
            format!("{origin} {reason}")
        } else {
            format!("{origin} {reason} cites {}", ids.join(" "))
        };
        return Ok((text, Vec::new()));
    }
    Ok((format!("subject {}", row.subject), Vec::new()))
}

// [SOT:code:history-verb] Every change of a file or a symbol, newest first; `before` pages to older ones.
pub(super) fn history(index: &CodeIndex, thing: &str, before: Option<&str>) -> Result<String, String> {
    let raw = thing.trim();
    if raw.is_empty() {
        return Err("history needs a file path or a symbol".into());
    }
    let path = if is_file_thing(index, raw) { Some(normalize_path(raw)) } else { None };
    let incomplete = ensure_history(index, path.as_deref());
    let db = index.db();
    let mut rows = if let Some(p) = &path {
        let mut all = collect_file_changes(db, p)?;
        for row in &mut all {
            row.symbols = symbols_of(db, &row.sha, &row.path, None)?;
        }
        all
    } else {
        collect_symbol_changes(index, raw)?
    };
    rows.sort_by(|a, b| {
        b.at.cmp(&a.at)
            .then_with(|| b.sha.cmp(&a.sha))
            .then_with(|| a.path.cmp(&b.path))
    });
    if let Some(reachable) = head_reachable(index.root()) {
        let outside: HashSet<String> = rows
            .iter()
            .filter(|r| !reachable.contains(&r.sha))
            .map(|r| r.sha.clone())
            .collect();
        let inside: Vec<ChangeRow> = rows.into_iter().filter(|r| reachable.contains(&r.sha)).collect();
        if inside.is_empty() && !outside.is_empty() {
            return Ok(with_note(not_on_branch(index.root(), raw, &outside), incomplete));
        }
        rows = inside;
    }
    if rows.is_empty() {
        return Ok(with_note(format!("no history for {raw}"), incomplete));
    }
    let total = rows.len();
    let newest = &rows[0];
    let oldest = &rows[total - 1];
    let head = format!(
        "added {} in commit:{}, last changed {}, {} {}",
        date(oldest.at),
        short(&oldest.sha),
        date(newest.at),
        total,
        if total == 1 { "change" } else { "changes" }
    );
    let mut shown: Vec<&ChangeRow> = rows.iter().collect();
    if let Some(before) = before {
        let full = resolve_commit(db, index.root(), before)?;
        let at = commit_at(db, &full)?;
        shown.retain(|r| r.at < at || (r.at == at && r.sha.as_str() < full.as_str()));
    }
    let page: Vec<&ChangeRow> = shown.iter().take(PAGE).copied().collect();
    let older = shown.len().saturating_sub(page.len());
    let mut lines = vec![head];
    for row in &page {
        lines.push(render_row(index, row)?);
    }
    if older > 0
        && let Some(last) = page.last()
    {
        lines.push(format!(
            "{older} older changes: code history {raw} before commit:{}",
            short(&last.sha)
        ));
    }
    Ok(with_note(lines.join("\n"), incomplete))
}

// [SOT:code:revision] A commit id, a hex prefix, HEAD or either with `~<n>` or `^` parents.
fn resolve_commit(db: &Db, root: &Path, text: &str) -> Result<String, String> {
    let bad = || format!("not a commit id: {text}");
    let raw = text.trim();
    let id = raw.strip_prefix("commit:").or_else(|| raw.strip_prefix("c:")).unwrap_or(raw);
    if id.is_empty() || id.starts_with('-') {
        return Err(bad());
    }
    let split = id.find(|c| c == '~' || c == '^').unwrap_or(id.len());
    let (base, rest) = id.split_at(split);
    let steps = if rest.is_empty() {
        0
    } else if rest == "^" {
        1
    } else if let Some(n) = rest.strip_prefix('~') {
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        n.parse::<usize>().map_err(|_| bad())?
    } else {
        return Err(bad());
    };
    let mut cur = if base == "HEAD" {
        let out = git_output(root, &["rev-list", "HEAD"]).map_err(|_| bad())?;
        let head = out.lines().next().unwrap_or("").trim().to_string();
        if !is_full_sha(&head) {
            return Err(bad());
        }
        head
    } else if !base.is_empty() && base.bytes().all(|b| b.is_ascii_hexdigit()) {
        let lower = base.to_ascii_lowercase();
        let pattern = format!("{lower}%");
        let found: Option<String> = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT sha FROM h_commits WHERE sha = ?1 OR sha LIKE ?2 ORDER BY sha LIMIT 1",
                    [&lower, &pattern],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .map_err(err)?;
        found.ok_or_else(bad)?
    } else {
        return Err(bad());
    };
    for _ in 0..steps {
        let parents = commit_parents(db, &cur).map_err(|_| format!("no commit {text}"))?;
        let Some(parent) = parents.split_whitespace().next() else {
            return Err(bad());
        };
        cur = parent.to_string();
    }
    let key = cur.clone();
    let found: Option<String> = db
        .read(move |c| {
            Ok(c.query_row("SELECT sha FROM h_commits WHERE sha = ?1", [&key], |r| r.get(0)).optional()?)
        })
        .map_err(err)?;
    found.ok_or_else(|| format!("no commit {text}"))
}

fn commit_at(db: &Db, sha: &str) -> Result<i64, String> {
    let key = sha.to_string();
    let at: Option<i64> = db
        .read(move |c| {
            Ok(c.query_row("SELECT at FROM h_commits WHERE sha = ?1", [&key], |r| r.get::<_, i64>(0)).optional()?)
        })
        .map_err(err)?;
    at.ok_or_else(|| format!("no commit {sha}"))
}

fn commit_parents(db: &Db, sha: &str) -> Result<String, String> {
    let key = sha.to_string();
    let parents: Option<String> = db
        .read(move |c| {
            Ok(c.query_row("SELECT parents FROM h_commits WHERE sha = ?1", [&key], |r| r.get::<_, String>(0)).optional()?)
        })
        .map_err(err)?;
    parents.ok_or_else(|| format!("no commit {sha}"))
}

fn head_reachable(root: &Path) -> Option<HashSet<String>> {
    let out = git_output(root, &["rev-list", "HEAD"]).ok()?;
    Some(out.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

fn not_on_branch(root: &Path, what: &str, commits: &HashSet<String>) -> String {
    let branches = branches_with(root, commits);
    if branches.is_empty() {
        format!("{what} is not on this branch")
    } else {
        format!("{what} is not on this branch; it is on {}", branches.join(", "))
    }
}

fn branches_with(root: &Path, commits: &HashSet<String>) -> Vec<String> {
    let mut found = Vec::new();
    for (branch, tip) in ref_tips(root) {
        let args = ["rev-list", tip.as_str()];
        if let Ok(out) = git_output(root, &args)
            && out.lines().any(|line| commits.contains(line.trim()))
        {
            found.push(branch);
        }
    }
    found
}

fn git_common_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let link = std::fs::read_to_string(&dot_git).ok()?;
        let path = Path::new(link.trim().strip_prefix("gitdir:")?.trim());
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        }
    };
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => git_dir.join(text.trim()),
        Err(_) => git_dir,
    };
    Some(common)
}

fn ref_tips(root: &Path) -> BTreeMap<String, String> {
    let mut tips = BTreeMap::new();
    let Some(common) = git_common_dir(root) else {
        return tips;
    };
    let mut stack = vec![(common.join("refs").join("heads"), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            let branch = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if path.is_dir() {
                stack.push((path, branch));
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let sha = text.trim();
                if is_full_sha(sha) {
                    tips.insert(branch, sha.to_string());
                }
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(common.join("packed-refs")) {
        for line in text.lines() {
            if line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(sha), Some(name)) = (parts.next(), parts.next()) else {
                continue;
            };
            if let Some(branch) = name.strip_prefix("refs/heads/")
                && is_full_sha(sha)
            {
                tips.entry(branch.to_string()).or_insert_with(|| sha.to_string());
            }
        }
    }
    tips
}

fn diff_label(path: &str, commit: Option<&str>) -> String {
    match commit {
        Some(c) => format!("{path} {c}"),
        None => path.to_string(),
    }
}

fn cut_lines(text: &str, path: &str, commit: Option<&str>, from_line: Option<usize>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = from_line.unwrap_or(1).max(1) - 1;
    if start >= lines.len() {
        return format!("no more lines: code diff {}", diff_label(path, commit));
    }
    let end = (start + DIFF_LINES).min(lines.len());
    let mut out = lines[start..end].join("\n");
    if end < lines.len() {
        let more = lines.len() - end;
        let next = end + 1;
        out.push_str(&format!(
            "\n{more} more lines: code diff {} from {next}",
            diff_label(path, commit)
        ));
    }
    out
}

fn diff_section(text: &str, path: &str) -> String {
    let header = format!("diff --git a/{path} b/{path}");
    let prefix = format!("diff --git a/{path} ");
    let mut picked = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            inside = line == header.as_str() || line.starts_with(&prefix);
        }
        if inside {
            picked.push(line);
        }
    }
    picked.join("\n")
}

// [SOT:code:diff-verb] The hunks of one file in one commit, or its uncommitted change.
pub(super) fn diff(index: &CodeIndex, path: &str, commit: Option<&str>, from_line: Option<usize>) -> Result<String, String> {
    let path = normalize_path(path.trim());
    if !crate::git::runner::relative(&path) {
        return Err(format!("not a repository path: {path}"));
    }
    let incomplete = ensure_history(index, Some(&path));
    let db = index.db();
    let text = match commit {
        Some(commit) => {
            let label = commit.trim();
            let full = resolve_commit(db, index.root(), label)?;
            if let Some(reachable) = head_reachable(index.root())
                && !reachable.contains(&full)
            {
                let commits = HashSet::from([full.clone()]);
                return Ok(with_note(
                    not_on_branch(index.root(), &format!("{path} in {label}"), &commits),
                    incomplete,
                ));
            }
            let cached: Option<String> = {
                let sha = full.clone();
                let p = path.clone();
                db.read(move |c| {
                    Ok(c.query_row(
                        "SELECT text FROM h_hunks WHERE sha = ?1 AND path = ?2",
                        [&sha, &p],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?)
                })
                .map_err(err)?
            };
            let output = match cached {
                Some(text) => text,
                None => {
                    let parents = commit_parents(db, &full)?;
                    let Some(old) = parents.split_whitespace().next().map(str::to_string) else {
                        return Ok(with_note(format!("commit {} has no parent", short(&full)), incomplete));
                    };
                    if !is_full_sha(&old) {
                        return Err(format!("invalid parent {old} for commit {}", short(&full)));
                    }
                    let args = [
                        "diff",
                        "--no-color",
                        "--no-ext-diff",
                        "--unified=3",
                        old.as_str(),
                        full.as_str(),
                        "--",
                        path.as_str(),
                    ];
                    let produced = git_output(index.root(), &args).map_err(err)?;
                    let store_text = produced.clone();
                    let store_sha = full.clone();
                    let store_path = path.clone();
                    let at = teff_store::now_ms();
                    db.write(move |tx| {
                        tx.execute(
                            "INSERT OR REPLACE INTO h_hunks (sha, path, text, at) VALUES (?1, ?2, ?3, ?4)",
                            rusqlite::params![store_sha, store_path, store_text, at],
                        )?;
                        tx.execute("DELETE FROM h_hunks WHERE at < ?1", [at - 30 * DAY_MS])?;
                        tx.execute(
                            "DELETE FROM h_hunks WHERE (sha, path) NOT IN (SELECT sha, path FROM h_hunks ORDER BY at DESC LIMIT 500)",
                            [],
                        )?;
                        Ok(())
                    })
                    .map_err(err)?;
                    produced
                }
            };
            cut_lines(&output, &path, Some(label), from_line)
        }
        None => {
            let output = git_output(index.root(), &["diff", "--no-color", "--no-ext-diff", "--unified=3", "HEAD"]).map_err(err)?;
            let section = diff_section(&output, &path);
            if section.is_empty() {
                return Ok(with_note(format!("no uncommitted change in {path}"), incomplete));
            }
            cut_lines(&section, &path, None, from_line)
        }
    };
    Ok(with_note(text, incomplete))
}
