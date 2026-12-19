//! The N-day archive: raw memory files into `memory-<from>_<to>.zip`, compiled files, recall kept (24/10).

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use chrono::TimeZone;
use globset::{GlobBuilder, GlobMatcher};
use rusqlite::types::ValueRef;
use serde_json::Value;
use teff_store::Db;
use tokio::sync::mpsc::Sender;

use crate::config::{ArchiveConfig, Settings};
use crate::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use crate::memory::store::{Trust, VerifyState};
use crate::memory::{MemoryError, Result};
use crate::protocol::Event;

pub mod compiled;
pub mod zipper;

use compiled::{Compiled, Line};
use zipper::{Item, Written};

const DAY_MS: i64 = 86_400_000;
/// A lock or `.part` file untouched this long belongs to a dead run.
const STALE: Duration = Duration::from_secs(3600);
/// Characters of a file kept in its recall row body.
const BODY_CHARS: usize = 8192;
/// Bytes of an entry `show` reads.
const SHOW_BYTES: u64 = 1 << 20;
/// The raw tables `db_rows` exports and deletes, children first.
const TABLES: [&str; 3] = ["tool_calls", "turn_facts", "messages"];

/// What one archive run moved, or would move with `--dry-run`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveReport {
    /// The zip written, `None` when nothing was due.
    pub zip: Option<PathBuf>,
    /// Every file selected, in the order written.
    pub files: Vec<PathBuf>,
    /// One line per step for the CLI.
    pub lines: Vec<String>,
}

/// A hook run on a finished zip.
pub type AfterWrite = Box<dyn Fn(&Path) + Send + Sync>;

// [SOT:mem:archive] The N-day archive of one project: zip, check, then delete; recall rows keep `archive:<zip>!<entry>`.
pub struct Archiver {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub library: PathBuf,
    pub settings: Arc<Settings>,
    /// Test hook: runs on the finished zip before it is checked.
    pub after_write: Option<AfterWrite>,
}

/// One file chosen for the zip.
struct Candidate {
    path: PathBuf,
    entry: String,
    modified_ms: i64,
    len: u64,
}

/// One raw table written to a temp file as JSONL.
struct Export {
    table: &'static str,
    path: PathBuf,
    ids: Vec<String>,
    first: i64,
    last: i64,
}

/// Removes a file or folder when dropped.
struct Guard {
    path: PathBuf,
    dir: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = if self.dir { fs::remove_dir_all(&self.path) } else { fs::remove_file(&self.path) };
    }
}

fn invalid(what: &str, error: impl std::fmt::Display) -> MemoryError {
    MemoryError::Invalid(format!("archive {what}: {error}"))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn modified_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The local `YYYY-MM-DD` of a millisecond stamp.
fn day(ms: i64) -> String {
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(|| "1970-01-01".to_string(), |d| d.format("%Y-%m-%d").to_string())
}

fn day_keys(ms: i64) -> String {
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%Y-%m-%d %Y-%m").to_string())
        .unwrap_or_default()
}

fn unix(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The one-line summary of a file: its `description`, first heading, or first line.
fn summarize(text: &str, entry: &str) -> String {
    let description = text
        .starts_with("---")
        .then(|| {
            text.lines()
                .skip(1)
                .take_while(|l| l.trim() != "---")
                .find_map(|l| {
                    let (key, value) = l.split_once(':')?;
                    (key.trim() == "description").then(|| value.trim().trim_matches(['\'', '"']).to_string())
                })
        })
        .flatten()
        .filter(|s| !s.is_empty() && s != "|" && s != ">");
    let heading = text.lines().find_map(|l| {
        let rest = l.trim_start().strip_prefix('#')?.trim_start_matches('#');
        rest.starts_with(' ').then(|| rest.trim().to_string())
    });
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && *l != "---").map(str::to_string);
    let line = flat(&description.or(heading).or(first).unwrap_or_default());
    let line = if line.is_empty() { entry.to_string() } else { line };
    line.chars().take(200).collect()
}

/// Stdout of `git <args>` run in `root`, within 30 seconds.
fn git_text(root: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let child = command.spawn().map_err(|e| e.to_string())?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(child.wait_with_output());
    });
    let output = receive.recv_timeout(Duration::from_secs(30)).map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("git {} exited with {}", args.first().copied().unwrap_or(""), output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn is_class(entry: &str, words: &[&str]) -> bool {
    let lower = entry.to_lowercase();
    words.iter().any(|w| lower.contains(w))
}

fn is_decision(entry: &str) -> bool {
    is_class(entry, &["decision"])
        || entry
            .to_lowercase()
            .split('/')
            .any(|s| s == "adr" || s.starts_with("adr-") || s.starts_with("adr_"))
}

fn is_failure(entry: &str, head: &str) -> bool {
    is_class(entry, &["fail", "blocked", "error"]) || head.lines().any(|l| l.trim_start().starts_with("BLOCKED"))
}

/// The rows of `table` older than `cutoff` as JSONL in `path`; `None` when there are none.
fn dump(c: &rusqlite::Connection, table: &'static str, cutoff: i64, path: &Path) -> std::result::Result<Option<Export>, String> {
    let sql = format!("SELECT * FROM {table} WHERE {} ORDER BY created_at, id", where_old(table));
    let mut stmt = c.prepare(&sql).map_err(|e| e.to_string())?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_string).collect();
    let mut rows = stmt.query([cutoff]).map_err(|e| e.to_string())?;
    let mut export = Export { table, path: path.to_path_buf(), ids: Vec::new(), first: i64::MAX, last: i64::MIN };
    let mut out: Option<BufWriter<File>> = None;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mut map = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i).map_err(|e| e.to_string())? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => Value::from(n),
                ValueRef::Real(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
                ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(b) => Value::String(crate::hexid::hex(b)),
            };
            map.insert(name.clone(), value);
        }
        let id = map.get("id").and_then(Value::as_str).map(str::to_string).ok_or("row without id")?;
        let at = map.get("created_at").and_then(Value::as_i64).unwrap_or(0);
        if out.is_none() {
            out = Some(BufWriter::new(File::create(path).map_err(|e| e.to_string())?));
        }
        if let Some(writer) = out.as_mut() {
            writeln!(writer, "{}", Value::Object(map)).map_err(|e| e.to_string())?;
        }
        export.ids.push(id);
        export.first = export.first.min(at);
        export.last = export.last.max(at);
    }
    let Some(mut writer) = out else {
        return Ok(None);
    };
    writer.flush().map_err(|e| e.to_string())?;
    writer.into_inner().map_err(|e| e.to_string())?.sync_all().map_err(|e| e.to_string())?;
    Ok(Some(export))
}

/// The WHERE condition (one `?1`: the cutoff) of the raw rows that may leave `table`.
fn where_old(table: &str) -> &'static str {
    if table == "messages" {
        "created_at < ?1 AND id NOT IN (SELECT message_id FROM tool_calls WHERE message_id IS NOT NULL AND created_at >= ?1)"
    } else {
        "created_at < ?1"
    }
}

/// One walk over a base folder or file.
struct Walk<'a> {
    archiver: &'a Archiver,
    base: &'a Path,
    matcher: Option<GlobMatcher>,
    skip: &'a [PathBuf],
    cutoff: i64,
    found: &'a mut BTreeMap<PathBuf, Candidate>,
}

impl Walk<'_> {
    fn visit(&mut self, path: &Path, depth: usize) {
        if depth > 64 || self.skip.iter().any(|s| path.starts_with(s)) {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if meta.file_type().is_symlink()
            || name == ".git"
            || name.starts_with(".env")
            || (name == "state"
                && path
                    .parent()
                    .and_then(|p| p.file_name())
                    .is_some_and(|n| n == std::ffi::OsStr::new(".teff")))
        {
            return;
        }
        if meta.is_dir() {
            let Ok(read) = fs::read_dir(path) else {
                return;
            };
            let mut children: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
            children.sort();
            for child in children {
                self.visit(&child, depth + 1);
            }
        } else if meta.is_file() {
            self.file(path, &meta, &name);
        }
    }

    fn file(&mut self, path: &Path, meta: &fs::Metadata, name: &str) {
        if name.starts_with("memory.teffdb")
            || name.starts_with("code.teffdb")
            || name.starts_with("index.db")
        {
            return;
        }
        if let Some(matcher) = &self.matcher {
            match path.strip_prefix(self.base) {
                Ok(rel) if matcher.is_match(rel) => {}
                _ => return,
            }
        }
        let modified = modified_ms(meta);
        if modified >= self.cutoff {
            return;
        }
        self.found.insert(
            path.to_path_buf(),
            Candidate { path: path.to_path_buf(), entry: self.archiver.entry_name(path), modified_ms: modified, len: meta.len() },
        );
    }
}

impl Archiver {
    pub fn new(db: Arc<Db>, root: PathBuf, library: PathBuf, settings: Arc<Settings>) -> Self {
        Archiver { db, root, library, settings, after_write: None }
    }

    fn cfg(&self) -> &ArchiveConfig {
        &self.settings.config.memory.archive
    }

    /// A configured folder: empty is `default`, a relative one is under the project root.
    fn folder(&self, value: &str, default: PathBuf) -> PathBuf {
        let value = value.trim();
        if value.is_empty() {
            default
        } else {
            self.root.join(value)
        }
    }

    fn out_dir(&self) -> PathBuf {
        out_dir_for(&self.root, &self.library, &self.cfg().out)
    }

    fn compiled_dir(&self) -> PathBuf {
        self.folder(&self.cfg().compiled, self.out_dir().join("compiled"))
    }

    /// The zip entry name of a file: under the library, under the project, or elsewhere.
    fn entry_name(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.library) {
            return format!("library/{}", unix(rel));
        }
        if let Ok(rel) = path.strip_prefix(&self.root) {
            return unix(rel);
        }
        let parts: Vec<String> = path
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().replace([':', '\\', '?'], "")),
                _ => None,
            })
            .collect();
        format!("external/{}", parts.join("/"))
    }

    /// The `<zip>` part of `archive:<zip>!<entry>`: the file name in the default folder, else a path.
    fn zip_token(&self, zip: &Path) -> String {
        zip_token_for(&self.library, zip)
    }

    fn marker(&self) -> PathBuf {
        self.library.join(".archive-last-run")
    }

    /// The stamp of the last successful run.
    fn last_run(&self) -> Option<i64> {
        fs::read_to_string(self.marker()).ok().and_then(|s| s.trim().parse::<i64>().ok())
    }

    /// No run in the last day.
    fn due(&self, now: i64) -> bool {
        self.last_run().is_none_or(|last| now - last >= DAY_MS)
    }

    fn mark(&self, now: i64) {
        if self.library.is_dir() {
            let _ = fs::write(self.marker(), now.to_string());
        }
    }

    /// Files under the roots last modified before `cutoff`; `notes` gets what was left out and why.
    fn select(&self, cutoff: i64, notes: &mut Vec<String>) -> Vec<Candidate> {
        let skip = [self.out_dir(), self.compiled_dir()];
        let mut found = BTreeMap::new();
        let roots: Vec<&str> = self.cfg().roots.iter().map(|r| r.trim()).filter(|r| !r.is_empty()).collect();
        let base = self.library.join("handoffs");
        Walk { archiver: self, base: &base, matcher: None, skip: &skip, cutoff, found: &mut found }.visit(&base, 0);
        for pattern in roots {
            let text = pattern.replace('\\', "/");
            let parts: Vec<&str> = text.split('/').collect();
            if parts.contains(&"..") {
                notes.push(format!("skipped root `{pattern}`: it contains `..`"));
                continue;
            }
            let literal = parts.iter().take_while(|p| !p.contains(['*', '?', '[', '{'])).count();
            let head = parts[..literal].join("/");
            let base = if Path::new(&text).is_absolute() {
                PathBuf::from(&head)
            } else if head.is_empty() {
                self.root.clone()
            } else {
                self.root.join(&head)
            };
            let matcher = if literal == parts.len() {
                None
            } else {
                match GlobBuilder::new(&parts[literal..].join("/")).literal_separator(true).build() {
                    Ok(glob) => Some(glob.compile_matcher()),
                    Err(error) => {
                        notes.push(format!("skipped root `{pattern}`: {error}"));
                        continue;
                    }
                }
            };
            Walk { archiver: self, base: &base, matcher, skip: &skip, cutoff, found: &mut found }.visit(&base, 0);
        }
        self.drop_protected(found.into_values().collect(), notes)
    }

    /// Leaves out repository files git tracks and shows clean in HEAD (unless `tracked`), and all of them when git cannot say.
    fn drop_protected(&self, list: Vec<Candidate>, notes: &mut Vec<String>) -> Vec<Candidate> {
        let in_repo = |c: &Candidate| c.path.strip_prefix(&self.root).is_ok() && c.path.strip_prefix(&self.library).is_err();
        if self.cfg().tracked || !list.iter().any(in_repo) {
            return list;
        }
        // Protection is decided by git from the project root; any git failure inside a work tree keeps every repository file.
        let protected = match git_text(&self.root, &["rev-parse", "--show-toplevel"]) {
            Ok(_) => git_text(&self.root, &["ls-files", "-z", "--cached", "--", "."]).and_then(|tracked| {
                let changed = git_text(&self.root, &["diff", "--relative", "--name-only", "-z", "HEAD", "--", "."])?;
                let changed: HashSet<&str> = changed.split('\0').filter(|p| !p.is_empty()).collect();
                Ok(Some(tracked.split('\0').filter(|p| !p.is_empty() && !changed.contains(p)).map(str::to_string).collect::<HashSet<String>>()))
            }),
            Err(_) if self.root.ancestors().any(|d| d.join(".git").exists()) => Err("git rev-parse failed".to_string()),
            Err(_) => Ok(None),
        };
        let protected = match protected {
            Ok(Some(set)) => Some(set),
            Ok(None) => return list,
            Err(error) => {
                notes.push(format!("kept every repository file: git failed: {error}"));
                None
            }
        };
        let mut kept = 0;
        let list = list
            .into_iter()
            .filter(|c| {
                if !in_repo(c) {
                    return true;
                }
                let rel = c.path.strip_prefix(&self.root).map(unix).unwrap_or_default();
                let archive = protected.as_ref().is_some_and(|set| !set.contains(&rel));
                kept += usize::from(!archive);
                archive
            })
            .collect();
        if kept > 0 {
            notes.push(format!("kept {kept} repository files: tracked and clean in HEAD (memory.archive.tracked)"));
        }
        list
    }

    fn count_rows(&self, cutoff: i64) -> Result<Vec<(&'static str, i64)>> {
        self.db.flush()?;
        Ok(self.db.read(|c| {
            let mut counts = Vec::new();
            for table in TABLES {
                let sql = format!("SELECT count(*) FROM {table} WHERE {}", where_old(table));
                counts.push((table, c.query_row(&sql, [cutoff], |r| r.get::<_, i64>(0))?));
            }
            Ok(counts)
        })?)
    }

    fn export_rows(&self, cutoff: i64, dir: &Path) -> Result<Vec<Export>> {
        self.db.flush()?;
        let mut exports = Vec::new();
        for table in TABLES {
            let path = dir.join(format!("{table}.jsonl"));
            let dumped = self.db.read(|c| Ok(dump(c, table, cutoff, &path)))?;
            if let Some(export) = dumped.map_err(|e| invalid("export", format!("{table}: {e}")))? {
                exports.push(export);
            }
        }
        Ok(exports)
    }

    /// Deletes the exported rows in one transaction.
    fn delete_rows(&self, exports: &[Export]) -> Result<()> {
        let work: Vec<(&'static str, Vec<String>)> = exports.iter().map(|e| (e.table, e.ids.clone())).collect();
        Ok(self.db.write(move |tx| {
            for table in TABLES {
                for (name, ids) in work.iter().filter(|(name, _)| *name == table) {
                    let mut stmt = tx.prepare(&format!("DELETE FROM {name} WHERE id = ?1"))?;
                    for id in ids {
                        stmt.execute([id])?;
                    }
                }
            }
            Ok(())
        })?)
    }

    /// Decision and failed-turn lines older than `cutoff`, cited by their database ids.
    fn db_lines(&self, cutoff: i64) -> Result<(Vec<Line>, Vec<Line>)> {
        self.db.flush()?;
        Ok(self.db.read(|c| {
            let mut decisions = Vec::new();
            let mut stmt = c.prepare(
                "SELECT id, created_at, coalesce(nullif(understanding, ''), input) FROM prompts WHERE created_at < ?1 ORDER BY created_at, id",
            )?;
            for row in stmt.query_map([cutoff], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
                let (id, at, text) = row?;
                decisions.push(Line { date: day(at), text, cite: format!("dec:{id}") });
            }
            let mut failures = Vec::new();
            let mut stmt = c.prepare(
                "SELECT session_id, turn, created_at, summary FROM turn_summaries WHERE status = 'FAILURE' AND created_at < ?1 ORDER BY created_at, session_id, turn",
            )?;
            let rows = stmt.query_map([cutoff], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
            })?;
            for row in rows {
                let (session, turn, at, text) = row?;
                failures.push(Line { date: day(at), text, cite: format!("turn:{session}:{turn}") });
            }
            Ok((decisions, failures))
        })?)
    }

    fn recall_row(&self, token: &str, c: &Candidate, w: &Written) -> RecallRow {
        let id = format!("archive:{token}!{}", c.entry);
        let binary = w.head.contains(&0);
        let text = if binary { String::new() } else { String::from_utf8_lossy(&w.head).into_owned() };
        let line = if binary { c.entry.clone() } else { summarize(&text, &c.entry) };
        RecallRow {
            id: id.clone(),
            kind: RecallKind::Memory,
            at: c.modified_ms,
            line,
            body: text.chars().take(BODY_CHARS).collect(),
            keys: Keys {
                path: c.entry.clone(),
                symbol: String::new(),
                tag: String::new(),
                meta: format!("{} archive", day_keys(c.modified_ms)),
            },
            trust: Trust::Harness,
            verify: VerifyState::Verified,
            source_ref: id,
            valid_from: Some(c.modified_ms),
            valid_to: None,
        }
    }

    /// Selects, zips, checks and only then deletes; `dry_run` only selects; `now` ignores the due check.
    pub fn run(&self, dry_run: bool, now: bool) -> Result<ArchiveReport> {
        self.run_with(dry_run, now, &AtomicBool::new(false), &|_| {})
    }

    /// `cancel` is read before the run starts writing; once `execute` begins it runs to its end.
    fn run_with(&self, dry_run: bool, now: bool, cancel: &AtomicBool, announce: &dyn Fn(usize)) -> Result<ArchiveReport> {
        let mut report = ArchiveReport::default();
        if cancel.load(Ordering::Acquire) {
            return Ok(report);
        }
        if !self.cfg().enabled {
            report.lines.push("archive is off (memory.archive.enabled = false)".into());
            return Ok(report);
        }
        let stamp = now_ms();
        if !dry_run && !now && !self.due(stamp) {
            report.lines.push("archive is not due; ran within the last day (--now runs it)".into());
            return Ok(report);
        }
        let cutoff = stamp - i64::from(self.cfg().after_days.clamp(1, 3650)) * DAY_MS;
        let mut notes = Vec::new();
        let files = self.select(cutoff, &mut notes);
        let counts = if self.cfg().db_rows { self.count_rows(cutoff)? } else { Vec::new() };
        report.lines.extend(notes);
        let rows: i64 = counts.iter().map(|(_, n)| n).sum();
        if files.is_empty() && rows == 0 {
            if !dry_run {
                self.mark(stamp);
            }
            report.lines.push("nothing to archive".into());
            return Ok(report);
        }
        if dry_run {
            for file in &files {
                report.lines.push(format!("would archive {} ({})", file.entry, day(file.modified_ms)));
                report.files.push(file.path.clone());
            }
            for (table, count) in counts.iter().filter(|(_, n)| *n > 0) {
                report.lines.push(format!("would export {count} {table} rows"));
            }
            return Ok(report);
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(report);
        }
        announce(files.len() + counts.iter().filter(|(_, n)| *n > 0).count());
        self.execute(files, cutoff, &mut report)?;
        self.mark(stamp);
        Ok(report)
    }

    fn execute(&self, files: Vec<Candidate>, cutoff: i64, report: &mut ArchiveReport) -> Result<()> {
        let out = self.out_dir();
        fs::create_dir_all(&out).map_err(|e| invalid("folder", format!("{}: {e}", out.display())))?;
        let _lock = self.lock(&out)?;
        let scratch = out.join(".tmp");
        let _ = fs::remove_dir_all(&scratch);
        fs::create_dir_all(&scratch).map_err(|e| invalid("folder", format!("{}: {e}", scratch.display())))?;
        let _scratch = Guard { path: scratch.clone(), dir: true };
        let exports = if self.cfg().db_rows { self.export_rows(cutoff, &scratch)? } else { Vec::new() };

        let mut items: Vec<Item> = files
            .iter()
            .map(|c| Item { name: c.entry.clone(), path: c.path.clone(), modified_ms: c.modified_ms })
            .collect();
        items.extend(exports.iter().map(|e| Item {
            name: format!("db/{}.jsonl", e.table),
            path: e.path.clone(),
            modified_ms: e.last,
        }));
        if items.is_empty() {
            return Ok(());
        }
        // Zips an earlier run left behind that already hold an item (a failure after the commit) are reused, not written again.
        remove_dead_parts(&out);
        let held = zipper::find_held(&self.existing_zips(&out, self.last_run()), &items, &|zip, i| {
            i >= files.len() || self.has_row(&format!("archive:{}!{}", self.zip_token(zip), items[i].name))
        });
        let mut written: Vec<Option<Written>> = vec![None; items.len()];
        let mut tokens = vec![String::new(); items.len()];
        let mut resumed: Vec<PathBuf> = Vec::new();
        for (i, hold) in held.into_iter().enumerate() {
            if let Some((zip, print)) = hold {
                tokens[i] = self.zip_token(&zip);
                written[i] = Some(print);
                if !resumed.contains(&zip) {
                    resumed.push(zip);
                }
            }
        }
        let was_held: Vec<bool> = written.iter().map(Option::is_some).collect();
        for zip in &resumed {
            report.lines.push(format!("resumed {} (already written and checked)", zip.display()));
        }
        report.zip = resumed.first().cloned();
        let fresh: Vec<usize> = (0..items.len()).filter(|i| written[*i].is_none()).collect();
        if !fresh.is_empty() {
            let stamps = fresh.iter().flat_map(|&i| match files.get(i) {
                Some(c) => vec![c.modified_ms],
                None => exports.get(i - files.len()).map(|e| vec![e.first, e.last]).unwrap_or_default(),
            });
            let (first, last) = stamps.fold((i64::MAX, i64::MIN), |(a, b), t| (a.min(t), b.max(t)));
            let stem = format!("memory-{}_{}", day(first), day(last));
            let mut zip = out.join(format!("{stem}.zip"));
            let mut n = 2;
            while zip.exists() || part_of(&zip).exists() {
                if n > 99 {
                    return Err(invalid("name", format!("too many zips named {stem}")));
                }
                zip = out.join(format!("{stem}-{n}.zip"));
                n += 1;
            }

            let fresh_items: Vec<Item> = fresh.iter().map(|&i| items[i].clone()).collect();
            let wrote = zipper::write(&zip, &fresh_items)?;
            if let Some(hook) = &self.after_write {
                hook(&zip);
            }
            if wrote.len() != fresh_items.len() {
                let _ = fs::remove_file(&zip);
                return Err(invalid("write", format!("{} records for {} files", wrote.len(), fresh_items.len())));
            }
            if let Err(error) = zipper::verify(&zip, &wrote) {
                let _ = fs::remove_file(&zip);
                return Err(error);
            }
            report.zip = Some(zip.clone());
            report.lines.push(format!("wrote {} ({} entries, checked)", zip.display(), wrote.len()));
            let token = self.zip_token(&zip);
            let index = RecallIndex::new(self.db.clone(), self.settings.config.memory.recall.weights);
            let mut added: Vec<String> = Vec::new();
            for (&i, w) in fresh.iter().zip(wrote) {
                tokens[i] = token.clone();
                if let Some(c) = files.get(i) {
                    let row = self.recall_row(&token, c, &w);
                    if let Err(error) = index.upsert(&row) {
                        for done in &added {
                            let _ = index.remove(done);
                        }
                        let _ = fs::remove_file(&zip);
                        report.zip = None;
                        return Err(error);
                    }
                    added.push(row.id);
                }
                written[i] = Some(w);
            }
        }
        let written = complete(written)?;

        let rows: Vec<RecallRow> = files.iter().zip(&written).enumerate().map(|(i, (c, w))| self.recall_row(&tokens[i], c, w)).collect();
        // a resumed item's row is refreshed from the current file, so the index and the compiled lines agree
        let index = RecallIndex::new(self.db.clone(), self.settings.config.memory.recall.weights);
        for (row, _) in rows.iter().zip(&was_held).filter(|(_, held)| **held) {
            index.upsert(row).map_err(|e| invalid("recall", format!("{e}; originals kept")))?;
        }
        let mut compiled = Compiled::default();
        for ((c, w), row) in files.iter().zip(&written).zip(&rows) {
            let head = String::from_utf8_lossy(&w.head);
            let line = |text: String| Line { date: day(c.modified_ms), text, cite: row.id.clone() };
            compiled.timeline.push(line(row.line.clone()));
            compiled.index.push(Line { date: String::new(), text: c.entry.clone(), cite: row.id.clone() });
            if is_decision(&c.entry) {
                compiled.decisions.push(line(row.line.clone()));
            }
            if is_failure(&c.entry, &head) {
                compiled.failures.push(line(row.line.clone()));
            }
        }
        for (k, export) in exports.iter().enumerate() {
            let cite = format!("archive:{}!db/{}.jsonl", tokens[files.len() + k], export.table);
            let text = format!("{} {} rows exported from the database", export.ids.len(), export.table);
            compiled.timeline.push(Line { date: day(export.last), text, cite: cite.clone() });
            compiled.index.push(Line { date: String::new(), text: format!("db/{}.jsonl", export.table), cite });
        }
        let (decisions, failures) = self.db_lines(cutoff)?;
        compiled.decisions.extend(decisions);
        compiled.failures.extend(failures);
        compiled::update(&self.compiled_dir(), &compiled)
            .map_err(|e| invalid("compiled files", format!("{e}; originals kept")))?;

        if !exports.is_empty() {
            self.delete_rows(&exports).map_err(|e| invalid("database rows", format!("{e}; originals kept")))?;
            for export in &exports {
                report.lines.push(format!("exported and deleted {} {} rows", export.ids.len(), export.table));
            }
        }
        for (i, (c, w)) in files.iter().zip(&written).enumerate() {
            report.files.push(c.path.clone());
            let same = w.len == c.len
                && fs::symlink_metadata(&c.path).is_ok_and(|m| m.is_file() && m.len() == c.len && modified_ms(&m) == c.modified_ms);
            if !same {
                report.lines.push(format!("kept {}: changed while archiving", c.entry));
            } else if let Err(error) = fs::remove_file(&c.path) {
                report.lines.push(format!("kept {}: {error}", c.entry));
            } else {
                report.lines.push(format!("archived {} -> {}", c.entry, tokens[i]));
            }
        }
        Ok(())
    }

    /// The `memory-*.zip` files in `out` written at or after `since` (all of them with `None`), by name.
    fn existing_zips(&self, out: &Path, since: Option<i64>) -> Vec<PathBuf> {
        let mut zips: Vec<PathBuf> = fs::read_dir(out)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|path| {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                name.starts_with("memory-") && name.ends_with(".zip")
            })
            // a zip older than the last successful run is complete: only a failed run's zip can still hold an item
            .filter(|path| since.is_none_or(|last| fs::metadata(path).map_or(true, |m| modified_ms(&m) >= last)))
            .collect();
        zips.sort();
        zips
    }

    /// Whether the recall index holds row `id`.
    fn has_row(&self, id: &str) -> bool {
        let id = id.to_string();
        self.db.flush().is_ok()
            && self
                .db
                .read(move |c| Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM recall_rows WHERE id = ?1)", [&id], |r| r.get::<_, bool>(0))?))
                .unwrap_or(false)
    }

    /// One run at a time per out folder; a lock older than an hour is stale.
    fn lock(&self, out: &Path) -> Result<Guard> {
        let path = out.join(".lock");
        for _ in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Guard { path, dir: false }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = is_stale(&path);
                    if !stale {
                        return Err(invalid("lock", "another archive run is in progress"));
                    }
                    let _ = fs::remove_file(&path);
                }
                Err(e) => return Err(invalid("lock", format!("{}: {e}", path.display()))),
            }
        }
        Err(invalid("lock", "cannot take the lock"))
    }
}

/// Whether `path` was last modified longer ago than [`STALE`].
fn is_stale(path: &Path) -> bool {
    fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE)
}

/// The `.part` file `zipper::write` fills for `zip`.
fn part_of(zip: &Path) -> PathBuf {
    let mut part = zip.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

/// Removes every `memory-*.zip.part` in `out` that is older than [`STALE`]; a fresh one may be a live writer's. Call under the lock.
fn remove_dead_parts(out: &Path) {
    for path in fs::read_dir(out).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.starts_with("memory-") && name.ends_with(".zip.part") && is_stale(&path) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// The written records of every item, or an error when a slot is empty (a shifted pairing would put a record under the wrong file).
fn complete(written: Vec<Option<Written>>) -> Result<Vec<Written>> {
    written.into_iter().map(|w| w.ok_or_else(|| invalid("write", "a file has no written record"))).collect()
}

/// The `<zip>` part of `archive:<zip>!<entry>` for a zip of the project library `library`.
pub fn zip_token_for(library: &Path, zip: &Path) -> String {
    let default = library.join("archive");
    if zip.parent() == Some(default.as_path()) {
        return zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    match zip.strip_prefix(library) {
        Ok(rel) => unix(rel),
        Err(_) => zip.to_string_lossy().replace('\\', "/"),
    }
}

/// The archive folder: `out` empty is `<library>/archive`, a relative `out` is under the project `root`.
pub fn out_dir_for(root: &Path, library: &Path, out: &str) -> PathBuf {
    let out = out.trim();
    if out.is_empty() { library.join("archive") } else { root.join(out) }
}

/// Whether the zip `archive:<zip>!<entry>` names still holds the entry: `None` when the zip cannot be found or read.
pub fn entry_state(library: &Path, source_ref: &str) -> Option<bool> {
    let rest = source_ref.strip_prefix("archive:")?;
    let (name, entry) = rest.split_once(".zip!")?;
    let name = format!("{name}.zip");
    let token = Path::new(&name);
    if entry.is_empty() || token.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let zip = if token.is_absolute() {
        Some(token.to_path_buf())
    } else {
        [library.join(token), library.join("archive").join(token)].into_iter().find(|p| p.is_file())
    }?;
    zipper::names(&zip).ok().map(|names| names.iter().any(|n| n == entry))
}

/// The text of `archive:<zip>!<entry>` read from the zip under `library`; `None` for another source form.
pub fn read_entry(library: &Path, source_ref: &str) -> Result<Option<String>> {
    let Some(rest) = source_ref.strip_prefix("archive:") else {
        return Ok(None);
    };
    let Some((name, entry)) = rest.split_once(".zip!") else {
        return Err(invalid("reference", format!("`{source_ref}` is not archive:<zip>!<entry>")));
    };
    let name = format!("{name}.zip");
    let token = Path::new(&name);
    if entry.is_empty() || token.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid("reference", format!("`{source_ref}` is not a valid entry")));
    }
    let candidates = if token.is_absolute() {
        vec![token.to_path_buf()]
    } else {
        vec![library.join(token), library.join("archive").join(token)]
    };
    let Some(zip) = candidates.into_iter().find(|p| p.is_file()) else {
        return Err(invalid("read", format!("{name} not found")));
    };
    zipper::read(&zip, entry, SHOW_BYTES).map(Some)
}

/// Session start: runs the archive in the background when due; a failure is dropped, never shown.
/// The caller sets the returned flag at session end and joins the handle: a run not yet writing stops, one writing finishes.
pub fn start_due(
    db: Arc<Db>,
    root: PathBuf,
    library: PathBuf,
    settings: Arc<Settings>,
    events: Sender<Event>,
) -> Option<(tokio::task::JoinHandle<()>, Arc<AtomicBool>)> {
    if !settings.config.memory.archive.enabled {
        return None;
    }
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let task = runtime.spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let archiver = Archiver::new(db, root, library, settings);
            let _ = archiver.run_with(false, false, &stop, &|n| {
                let _ = events.blocking_send(Event::StatusNote { key: "archive".into(), text: format!("archiving {n} files") });
            });
        })
        .await;
    });
    Some((task, cancel))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str) -> Written {
        Written { name: name.into(), len: 1, crc: 0, head: Vec::new() }
    }

    #[test]
    fn an_empty_record_slot_is_an_error_not_a_shifted_pairing() {
        let slots = vec![Some(record("a")), None, Some(record("c"))];
        assert!(complete(slots).is_err());
        let all = complete(vec![Some(record("a")), Some(record("b"))]).unwrap();
        assert_eq!(all.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }
}
