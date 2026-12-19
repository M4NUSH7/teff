//! Citation verify on read: commits, paths, symbols, decision and turn rows, line hashes (24/07).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use teff_store::Db;

use super::store::{Memory, MemoryStore, MemoryType, Staleness, VerifyState};
use super::{MemoryError, Result};
use crate::sha::sha256_hex;

/// Longest a git check runs; a check that outlives it says nothing either way.
const GIT_BUDGET: Duration = Duration::from_secs(2);
/// Git checks one prompt may start on the retrieval path; sources past it get no verdict that turn.
pub const PROMPT_GIT_CHECKS: usize = 8;
/// Consecutive stale reads after which a code fact is archived.
pub const ARCHIVE_AFTER: i64 = 3;
/// Folders searched for the file of an ADR cited by number, after the configured one.
const ADR_DIRS: [&str; 3] = [".memory/decisions", "docs/decisions", "docs/adr"];

/// How a path citation stands against the file now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CiteState {
    Current,
    Moved,
    Changed,
    Gone,
}

impl CiteState {
    pub fn as_str(self) -> &'static str {
        match self {
            CiteState::Current => "current",
            CiteState::Moved => "moved",
            CiteState::Changed => "changed",
            CiteState::Gone => "gone",
        }
    }
}

/// One citation a memory (or a plan) carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cite {
    /// A decision id; a bare id that is not a generated one (`strict` false) and matches no row is not judged.
    Decision { id: String, strict: bool },
    /// A turn summary `session:turn`; a bare one of a made-up session (`strict` false) that matches no row is not judged.
    Turn { session: String, turn: i64, strict: bool },
    Commit(String),
    /// An ADR number such as `0033`.
    Adr(String),
    /// A repo path, with the cited line and the hash of that line at write time.
    Path { path: String, line: Option<usize>, hash: Option<String> },
    /// A code-index symbol id or name.
    Symbol(String),
    /// A prefixed citation that cannot be read or points outside the repo.
    Broken,
    /// Nothing to check: `init` and unrecognised bare words.
    Opaque,
}

fn turn(text: &str, strict: bool) -> Cite {
    match text.rsplit_once(':') {
        Some((session, n)) if !session.is_empty() => match n.parse::<i64>() {
            Ok(turn) => Cite::Turn { session: session.into(), turn, strict },
            Err(_) if strict => Cite::Broken,
            Err(_) => Cite::Opaque,
        },
        _ if strict => Cite::Broken,
        _ => Cite::Opaque,
    }
}

/// `path`, `path:line` or `path:line#hash`, the path relative and inside the repo.
fn path_cite(text: &str) -> Cite {
    let (rest, hash) = match text.rsplit_once('#') {
        Some((a, h)) if !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()) => (a, Some(h.to_string())),
        _ => (text, None),
    };
    let (path, line) = match rest.rsplit_once(':') {
        Some((p, n)) if n.parse::<usize>().is_ok() => (p, n.parse().ok()),
        _ => (rest, None),
    };
    let inside = !path.is_empty() && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)));
    if inside { Cite::Path { path: path.replace('\\', "/"), line, hash } } else { Cite::Broken }
}

/// Reads one `sources` entry (or a recall id) into a [`Cite`].
pub fn parse(source: &str) -> Cite {
    let s = source.trim();
    if let Some(id) = s.strip_prefix("dec:") {
        return if id.is_empty() { Cite::Broken } else { Cite::Decision { id: id.into(), strict: true } };
    }
    if let Some(rest) = s.strip_prefix("turn:") {
        return turn(rest, true);
    }
    if let Some(sha) = s.strip_prefix("commit:") {
        return Cite::Commit(sha.to_string());
    }
    if let Some(rest) = s.strip_prefix("adr:") {
        return if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) { Cite::Adr(rest.into()) } else { path_cite(rest) };
    }
    if let Some(id) = s.strip_prefix("sym:") {
        return if id.is_empty() { Cite::Broken } else { Cite::Symbol(id.into()) };
    }
    if let Some(rest) = s.strip_prefix("md:") {
        return path_cite(rest);
    }
    let pathish = |t: &str| t.contains(['/', '.', '\\']);
    // A bare id the store generates (32 hex digits) must resolve; any other bare word is not judged.
    let id_like = |t: &str| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit());
    match s.rsplit_once(':') {
        _ if s.is_empty() || s == "init" => Cite::Opaque,
        Some((head, n)) if n.parse::<i64>().is_ok() && !pathish(head) => turn(s, id_like(head)),
        None if !pathish(s) => Cite::Decision { id: s.into(), strict: id_like(s) },
        _ if pathish(s) => path_cite(s),
        _ => Cite::Opaque,
    }
}

// [SOT:mem:verify] The hash stored with a cited `file:line` at write time; compared again on read.
pub fn line_hash(line: &str) -> String {
    let digest = Sha256::digest(line.trim().as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

// [SOT:mem:cite] The state of one path citation: current, moved, changed or gone.
pub fn cite_state(root: &Path, source: &str, file_sha: Option<&str>) -> CiteState {
    let (path, line, hash) = match parse(source) {
        Cite::Path { path, line, hash } => (path, line, hash),
        // A broken path citation points outside the root; the other broken kinds name no file.
        Cite::Broken if !["dec:", "turn:", "sym:"].iter().any(|p| source.trim().starts_with(p)) => return CiteState::Gone,
        _ => return CiteState::Current,
    };
    let Some(bytes) = read_cited(root, &path) else {
        // A directory has no content to compare.
        return if resolve_cited(root, &path).is_some_and(|full| full.is_dir()) { CiteState::Current } else { CiteState::Gone };
    };
    let Some(hash) = hash else {
        let same = file_sha.is_none_or(|sha| sha == sha256_hex(&bytes));
        return if same { CiteState::Current } else { CiteState::Changed };
    };
    let text = String::from_utf8_lossy(&bytes);
    if line.and_then(|n| line_of(&text, n)).is_some_and(|l| line_hash(l) == hash) {
        CiteState::Current
    } else if text.lines().any(|l| line_hash(l) == hash) {
        CiteState::Moved
    } else {
        CiteState::Changed
    }
}

/// The file a `sources` entry cites, when it is a path citation.
pub(super) fn cited_path(source: &str) -> Option<String> {
    match parse(source) {
        Cite::Path { path, .. } => Some(path),
        _ => None,
    }
}

/// The bytes of `path` when it is a readable file that resolves inside `root`.
pub(super) fn read_cited(root: &Path, path: &str) -> Option<Vec<u8>> {
    std::fs::read(resolve_cited(root, path)?).ok()
}

/// `path` canonicalized, when it exists and resolves inside `root`.
fn resolve_cited(root: &Path, path: &str) -> Option<PathBuf> {
    let full = root.join(path).canonicalize().ok()?;
    full.starts_with(root.canonicalize().ok()?).then_some(full)
}

/// The 1-based `line` of `text`.
fn line_of(text: &str, line: usize) -> Option<&str> {
    line.checked_sub(1).and_then(|n| text.lines().nth(n))
}

/// Adds `#hash` to every `path:line` entry of `sources` whose line can be read under `root`.
pub fn stamp(root: &Path, sources: &mut [String]) {
    for s in sources.iter_mut() {
        if let Cite::Path { path, line: Some(line), hash: None } = parse(s)
            && let Ok(text) = std::fs::read_to_string(root.join(&path))
            && let Some(text) = line_of(&text, line)
        {
            *s = format!("{path}:{line}#{}", line_hash(text));
        }
    }
}

/// The project root a store, compiler or retrieval uses when none was given: the working folder.
pub fn default_root() -> PathBuf {
    std::env::current_dir().unwrap_or_default()
}

/// Whether the ADR numbered `number` has a file in `dirs` (relative to `root`).
pub fn adr_exists(root: &Path, dirs: &[&str], number: &str) -> bool {
    let Ok(n) = number.parse::<u32>() else {
        return false;
    };
    let (padded, tag) = (format!("{n:04}"), format!("adr-{n:04}"));
    dirs.iter().chain(ADR_DIRS.iter()).any(|dir| {
        std::fs::read_dir(root.join(dir)).is_ok_and(|rd| {
            rd.filter_map(|e| e.ok()).any(|e| {
                let name = e.file_name().to_string_lossy().to_lowercase();
                name.starts_with(&padded) || name.starts_with(&tag)
            })
        })
    })
}

/// Runs `git args` in `root` for at most [`GIT_BUDGET`]: whether it exited 0; `None` when it could not run.
fn git_ok(root: &Path, args: &[&str]) -> Option<bool> {
    if !root.join(".git").exists() {
        return Some(false);
    }
    let mut child = Command::new("git")
        .arg("--no-pager")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) if start.elapsed() < GIT_BUDGET => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// What a session-long verifier remembers: verdicts by source, memories already counted stale.
struct Session {
    /// Git checks one prompt may start.
    cap: usize,
    /// `git_runs` when the current prompt began.
    mark: AtomicUsize,
    verdicts: Mutex<HashMap<String, Option<bool>>>,
    bumped: Mutex<HashSet<String>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Re-checks a memory's citations against the repo, the code index and `teff.db`.
pub struct Verifier {
    pub db: Arc<Db>,
    pub root: PathBuf,
    session: Option<Session>,
    git_runs: AtomicUsize,
}

impl Verifier {
    pub fn new(db: Arc<Db>, root: PathBuf) -> Self {
        Verifier { db, root, session: None, git_runs: AtomicUsize::new(0) }
    }

    // [SOT:mem:verify] A verifier that lives for a session: each source is checked once, a stale memory counts once, and a prompt starts at most `git_cap` git checks.
    pub fn per_session(mut self, git_cap: usize) -> Self {
        self.session = Some(Session {
            cap: git_cap,
            mark: AtomicUsize::new(0),
            verdicts: Mutex::new(HashMap::new()),
            bumped: Mutex::new(HashSet::new()),
        });
        self
    }

    /// The worst state over the memory's path citations: gone, changed, moved, current.
    pub fn cite_state_of(&self, m: &Memory) -> CiteState {
        // `file_sha` is of the first cited file, so no other file is compared with it.
        let first = m.sources.iter().find_map(|s| cited_path(s));
        m.sources
            .iter()
            .map(|s| cite_state(&self.root, s, m.file_sha.as_deref().filter(|_| cited_path(s) == first)))
            .max()
            .unwrap_or(CiteState::Current)
    }

    /// Starts a prompt: the git cap counts from here.
    pub fn begin_prompt(&self) {
        if let Some(s) = &self.session {
            s.mark.store(self.git_runs.load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }

    /// Git processes this verifier has started.
    pub fn git_runs(&self) -> usize {
        self.git_runs.load(Ordering::Relaxed)
    }

    /// Runs a git check; `None` (and `capped`) once the prompt's cap is spent.
    fn git(&self, args: &[&str], capped: &mut bool) -> Option<bool> {
        if !self.root.join(".git").exists() {
            return Some(false);
        }
        if let Some(s) = &self.session
            && self.git_runs.load(Ordering::Relaxed).saturating_sub(s.mark.load(Ordering::Relaxed)) >= s.cap
        {
            *capped = true;
            return None;
        }
        self.git_runs.fetch_add(1, Ordering::Relaxed);
        git_ok(&self.root, args)
    }

    /// `check`, remembered by `key` for the session; a verdict withheld by the git cap is not remembered.
    fn verdict(&self, key: &str, cite: &Cite) -> Option<bool> {
        let Some(s) = &self.session else {
            return self.check(cite);
        };
        if let Some(v) = locked(&s.verdicts).get(key) {
            return *v;
        }
        let mut capped = false;
        let v = self.check_with(cite, &mut capped);
        if !capped {
            locked(&s.verdicts).insert(key.to_string(), v);
        }
        v
    }

    /// True the first time this session sees `id` stale.
    fn first_stale(&self, id: &str) -> bool {
        self.session.as_ref().is_none_or(|s| locked(&s.bumped).insert(id.to_string()))
    }

    fn row(&self, sql: &str, args: impl rusqlite::Params) -> Option<bool> {
        self.db.read(|c| Ok(c.query_row(sql, args, |_| Ok(())).optional()?.is_some())).ok()
    }

    /// Whether `c` resolves: `Some(true)` it does, `Some(false)` it does not, `None` no verdict.
    pub fn check(&self, c: &Cite) -> Option<bool> {
        self.check_with(c, &mut false)
    }

    fn check_with(&self, c: &Cite, capped: &mut bool) -> Option<bool> {
        match c {
            Cite::Decision { id, strict } => {
                let found = self.row("SELECT 1 FROM prompts WHERE id = ?1", [id])?;
                (found || *strict).then_some(found)
            }
            Cite::Turn { session, turn, strict } => {
                let found = self.row("SELECT 1 FROM turn_summaries WHERE session_id = ?1 AND turn = ?2", params![session, turn])?;
                (found || *strict).then_some(found)
            }
            Cite::Commit(sha) => {
                if !(7..=40).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Some(false);
                }
                let sha = sha.to_lowercase();
                if self.row("SELECT 1 FROM commits WHERE sha LIKE ?1 || '%'", [&sha])? {
                    return Some(true);
                }
                self.git(&["cat-file", "-e", &format!("{sha}^{{commit}}")], capped)
            }
            Cite::Adr(n) => Some(adr_exists(&self.root, &[], n)),
            Cite::Path { path, line, hash } => self.path(path, *line, hash.as_deref(), capped),
            Cite::Symbol(name) => self.row("SELECT 1 FROM cited_symbols WHERE symbol_id = ?1 OR name = ?1 OR qualified = ?1", [name]),
            Cite::Broken => Some(false),
            Cite::Opaque => None,
        }
    }

    /// The path exists in the working tree or at HEAD, and a stored line hash still matches.
    fn path(&self, path: &str, line: Option<usize>, hash: Option<&str>, capped: &mut bool) -> Option<bool> {
        let full = self.root.join(path);
        let on_disk = full.is_file();
        let text = if on_disk { std::fs::read_to_string(&full).ok() } else { None };
        if !on_disk && !self.git(&["cat-file", "-e", &format!("HEAD:{path}")], capped)? {
            return Some(false);
        }
        let Some(line) = line else {
            return Some(true);
        };
        // A file only at HEAD cannot be read here: a stored hash gets no verdict, a bare line number holds.
        let Some(text) = text else {
            return hash.is_none().then_some(true);
        };
        Some(line_of(&text, line).is_some_and(|l| hash.is_none_or(|h| line_hash(l) == h)))
    }

    /// Whether a citation written as `key` (`mem:`, `dec:`, `turn:`, `commit:`, `adr:`, `sym:`) resolves; no verdict is a no.
    pub fn resolves(&self, key: &str) -> bool {
        let _ = self.db.flush();
        if let Some(id) = key.strip_prefix("mem:") {
            return MemoryStore::new(self.db.clone()).resolve(id).is_ok_and(|m| m.deleted_at.is_none());
        }
        self.check(&parse(key)) == Some(true)
    }

    /// Verifies the row `id` (a recall id such as `mem:<id>`), writes the result to `verify` and returns it.
    pub fn check_id(&self, id: &str) -> Result<VerifyState> {
        self.db.flush()?;
        let store = MemoryStore::new(self.db.clone());
        let Some(key) = id.strip_prefix("mem:").or_else(|| (!id.contains(':')).then_some(id)) else {
            return if id.starts_with("archive:") { self.check_archive(id) } else { self.check_other(id) };
        };
        let m = store.resolve(key)?;
        if m.deleted_at.is_some() {
            return Err(MemoryError::NotFound(id.to_string()));
        }
        let mut cites: Vec<(String, Cite)> = m.sources.iter().map(|s| (s.trim().to_string(), parse(s))).collect();
        cites.extend(m.symbols.iter().map(|s| (format!("sym:{s}"), Cite::Symbol(s.clone()))));
        // A moved line still holds; only `counted` reaches the archive rule, never a changed file alone.
        let counted = fold(cites.iter().map(|(key, c)| match c {
            Cite::Path { hash: Some(_), .. } if cite_state(&self.root, key, None) == CiteState::Moved => Some(true),
            _ => self.verdict(key, c),
        }));
        let state = if self.cite_state_of(&m) >= CiteState::Changed { VerifyState::Stale } else { counted };
        if state != m.verify {
            store.set_verify(&m.id, state)?;
        }
        if counted == VerifyState::Stale {
            if self.first_stale(&m.id) {
                let failures = self.bump(&m.id)?;
                if failures >= ARCHIVE_AFTER && m.kind == MemoryType::Fact && m.staleness == Staleness::Fresh {
                    store.set_staleness(&m.id, Staleness::Archived)?;
                }
            }
        } else if m.verify == VerifyState::Stale {
            self.reset(&m.id)?;
        }
        Ok(state)
    }

    /// A decision, turn, commit or markdown row of the index: the thing it names exists.
    fn check_other(&self, id: &str) -> Result<VerifyState> {
        let verdict = self.verdict(id, &parse(id));
        self.settle_row(id, verdict)
    }

    /// An archived file `archive:<zip>!<entry>`: the zip holds the entry; a zip that cannot be read gives no verdict.
    fn check_archive(&self, id: &str) -> Result<VerifyState> {
        let library = self.db.path().parent().map(PathBuf::from).unwrap_or_default();
        let verdict = super::archive::entry_state(&library, id);
        self.settle_row(id, verdict)
    }

    /// Writes the state `verdict` means to the recall row `id` and returns it.
    fn settle_row(&self, id: &str, verdict: Option<bool>) -> Result<VerifyState> {
        let state = match verdict {
            Some(true) => VerifyState::Verified,
            Some(false) => VerifyState::Stale,
            None => VerifyState::Unchecked,
        };
        let (row, set) = (id.to_string(), state.as_str());
        self.db.write(move |tx| {
            tx.execute("UPDATE recall_rows SET verify = ?1 WHERE id = ?2 AND verify <> ?1", params![set, row])?;
            Ok(())
        })?;
        Ok(state)
    }

    /// Counts one more stale read of memory `id`; consecutive reads only (see `reset`).
    fn bump(&self, id: &str) -> Result<i64> {
        let key = format!("verify_fail:{id}");
        Ok(self.db.write(move |tx| {
            tx.execute(
                "INSERT INTO recall_meta (source, watermark) VALUES (?1, 1)
                 ON CONFLICT(source) DO UPDATE SET watermark = watermark + 1",
                [&key],
            )?;
            Ok(tx.query_row("SELECT watermark FROM recall_meta WHERE source = ?1", [&key], |r| r.get(0))?)
        })?)
    }

    fn reset(&self, id: &str) -> Result<()> {
        let key = format!("verify_fail:{id}");
        Ok(self.db.write(move |tx| {
            tx.execute("DELETE FROM recall_meta WHERE source = ?1", [&key])?;
            Ok(())
        })?)
    }
}

/// Stale when any citation fails, verified when at least one holds and none fails, else unverified.
fn fold(results: impl Iterator<Item = Option<bool>>) -> VerifyState {
    let mut any = false;
    for r in results {
        match r {
            Some(false) => return VerifyState::Stale,
            Some(true) => any = true,
            None => {}
        }
    }
    if any { VerifyState::Verified } else { VerifyState::Unverified }
}
