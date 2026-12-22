//! What is derived from the repository's commits.

pub mod reasons;
pub mod scan;
pub mod watch;

pub use scan::{ScanReport, Want, scan};

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};

use crate::index::CodeIndex;

/// What the background history reader needs.
pub struct Start {
    pub index: Arc<CodeIndex>,
    /// `[index.history] on`: the events that start a read.
    pub on: Vec<String>,
    /// Run after each read that added commits; the session asks for reasons here.
    pub after_scan: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The commits one head reaches, cached per head and count of stored commits.
type Reach = (PathBuf, String, i64, Vec<String>);
static REACH: Mutex<Vec<Reach>> = Mutex::new(Vec::new());

// [SOT:history:start] Starts the background reader, `None` when `on` is empty; it ends when the index is asked to stop.
pub fn start(start: Start) -> Option<JoinHandle<()>> {
    if start.on.is_empty() {
        return None;
    }
    let index = start.index;
    let on = start.on;
    let after_scan = start.after_scan;
    std::thread::Builder::new()
        .name("history".into())
        .spawn(move || {
            let mut state = watch::WatchState::open(index.root());
            let mut last_busy = Instant::now();
            let mut idle_sent = false;
            if on.iter().any(|name| name.as_str() == watch::Event::Start.name()) {
                read(&index, &after_scan);
            }
            loop {
                if index.stop_requested() {
                    break;
                }
                if index.gate().busy() {
                    last_busy = Instant::now();
                    idle_sent = false;
                }
                let mut events = watch::poll(&mut state);
                if !index.gate().busy()
                    && !idle_sent
                    && last_busy.elapsed() >= Duration::from_secs(30)
                {
                    events.push(watch::Event::Idle);
                    idle_sent = true;
                }
                let wanted = events
                    .into_iter()
                    .filter(|event| on.iter().any(|name| name.as_str() == event.name()))
                    .collect::<Vec<_>>();
                if !wanted.is_empty() {
                    if wanted
                        .iter()
                        .any(|event| matches!(event, watch::Event::Checkout | watch::Event::Merge))
                    {
                        let _ = crate::index::view::head_moved(&index);
                    }
                    read(&index, &after_scan);
                }
                if index.wait_stop(Duration::from_secs(2)) {
                    break;
                }
            }
        })
        .ok()
}

fn read(index: &CodeIndex, after_scan: &Option<Arc<dyn Fn() + Send + Sync>>) {
    let mut added = 0usize;
    for _ in 0..1000 {
        if index.stop_requested() {
            break;
        }
        let Ok(report) = scan(index, Want::Step) else {
            break;
        };
        added += report.commits;
        if report.done || report.commits == 0 {
            break;
        }
    }
    if added > 0
        && let Some(callback) = after_scan
    {
        callback();
    }
}

// [SOT:history:view] The scanned commits the view's head reaches, newest first.
pub fn commits(index: &CodeIndex) -> crate::index::Result<Vec<String>> {
    let Some(dir) = watch::git_dir(index.root()) else {
        return Ok(Vec::new());
    };
    if dir.join("shallow").exists() {
        return Ok(Vec::new());
    }
    let head = match view_head(index) {
        Some(head) => head,
        None => match head_of(index.root()) {
            Some(head) => head,
            None => return Ok(Vec::new()),
        },
    };
    let scanned: i64 = index
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM h_commits", [], |r| r.get(0))?))?;
    {
        let cache = REACH.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, _, _, list)) = cache.iter().find(|(root, cached, count, _)| {
            root.as_path() == index.root() && cached == &head && *count == scanned
        }) {
            return Ok(list.clone());
        }
    }
    let Ok(output) = crate::memory::dig::git_output(index.root(), &["rev-list", &head]) else {
        return Ok(Vec::new());
    };
    let stored: HashSet<String> = index.db().read(|c| {
        let mut stmt = c.prepare("SELECT sha FROM h_commits")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    })?;
    let list: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|sha| !sha.is_empty() && stored.contains(*sha))
        .map(str::to_string)
        .collect();
    let mut cache = REACH.lock().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|(root, cached, _, _)| root.as_path() != index.root() || cached != &head);
    cache.push((index.root().to_path_buf(), head, scanned, list.clone()));
    if cache.len() > 8 {
        cache.remove(0);
    }
    Ok(list)
}

fn view_head(index: &CodeIndex) -> Option<String> {
    let id = index.view();
    if id == 0 {
        return None;
    }
    index
        .db()
        .read(|c| {
            Ok(c.query_row("SELECT head FROM views WHERE id = ?1", params![id], |r| {
                r.get::<_, String>(0)
            })
            .optional()?)
        })
        .ok()
        .flatten()
        .filter(|head| !head.is_empty())
}

fn head_of(root: &Path) -> Option<String> {
    let out = crate::memory::dig::git_output(root, &["rev-parse", "--verify", "HEAD"]).ok()?;
    let head = out.trim().to_string();
    (!head.is_empty()).then_some(head)
}
