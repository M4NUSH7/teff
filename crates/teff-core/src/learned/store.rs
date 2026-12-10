//! The learned-approval store: lookup, counting, promotion, removal, pin checks.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use teff_store::{Library, TeffHome};

use crate::protocol::ApprovalDecision;

use super::file::{self, Op, ParseFail, Read, Record};
use super::signature::{Learnable, Signature};

/// Allow-once approvals of one exact signature before it is remembered.
pub const PROMOTE_AFTER: u32 = 3;
/// Distinct approved exact entries sharing a general signature before it matches.
pub const GENERALISE_AFTER: usize = 2;

const PIN_KEY: &str = "permissions.toml";
const FILE_NAME: &str = "permissions.toml";
const PROJECT_LABEL: &str = ".teff/permissions.toml";
const GLOBAL_LABEL: &str = "global permissions.toml";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Project,
    Global,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Exact,
    General,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryState {
    Seen,
    Approved,
}

impl EntryState {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryState::Seen => "seen",
            EntryState::Approved => "approved",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "seen" => Some(EntryState::Seen),
            "approved" => Some(EntryState::Approved),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub level: Level,
    pub scope: Scope,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub sig: String,
    pub general: Option<String>,
    pub class: String,
    pub state: EntryState,
    pub count: u32,
    pub last: String,
    pub scope: Scope,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LearnError {
    #[error(".teff/permissions.toml is not pinned or changed outside teff; run /permissions accept")]
    Unpinned,
    #[error("io: {0}")]
    Io(String),
    #[error("parse: {0}")]
    Parse(String),
    #[error("library: {0}")]
    Library(String),
    #[error("no such entry")]
    NotFound,
}

type Stamp = Option<(SystemTime, u64)>;

#[derive(Default)]
struct Loaded {
    honoured: bool,
    records: Vec<Record>,
    warnings: Vec<String>,
}

#[derive(Default)]
struct Side {
    /// `None` means stale: the next access reloads.
    stamp: Option<Stamp>,
    loaded: Loaded,
}

struct Inner {
    library: Result<Library, String>,
    project: Side,
    global: Side,
    notes: Vec<String>,
}

/// What a fresh read of the project file found; `why` is set when it must not be written.
struct Snapshot {
    text: Option<String>,
    loaded: Loaded,
    why: Option<LearnError>,
}

// [SOT:perm:learn-store] Both scopes, the pin check and the in-process lock live here.
pub struct LearnedStore {
    project_path: PathBuf,
    global_path: PathBuf,
    project_id: String,
    inner: Mutex<Inner>,
}

fn stamp_of(path: &Path) -> Stamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.modified().unwrap_or(UNIX_EPOCH), m.len()))
}

fn today_string() -> String {
    file::today().format("%Y-%m-%d").to_string()
}

fn unhonoured(warning: String) -> Loaded {
    Loaded { honoured: false, records: Vec::new(), warnings: vec![warning] }
}

fn read_fail(label: &str, text: &str) -> Result<file::Parsed, Loaded> {
    file::parse(text).map_err(|f| match f {
        ParseFail::Syntax(m) => unhonoured(format!("{label} is not valid TOML ({m}); ignored")),
        ParseFail::TooMany => {
            unhonoured(format!("{label} has more than {} entries; ignored", file::MAX_ENTRIES))
        }
    })
}

fn entry_of(r: &Record, scope: Scope) -> Entry {
    Entry {
        id: r.id.clone(),
        sig: r.sig.clone(),
        general: r.general.clone(),
        class: r.class.clone(),
        state: r.state,
        count: r.count,
        last: r.last.clone(),
        scope,
    }
}

impl LearnedStore {
    pub fn open(project_root: &Path, home: &TeffHome, project_id: &str) -> Self {
        let library = Library::open(home).map_err(|e| e.to_string());
        let store = LearnedStore {
            project_path: project_root.join(".teff").join(FILE_NAME),
            global_path: home.root().join(FILE_NAME),
            project_id: project_id.to_string(),
            inner: Mutex::new(Inner {
                library,
                project: Side::default(),
                global: Side::default(),
                notes: Vec::new(),
            }),
        };
        store.refresh(&mut store.lock());
        store
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pin_of(&self, g: &Inner) -> Result<Option<String>, String> {
        let lib = g.library.as_ref().map_err(Clone::clone)?;
        lib.pinned(&self.project_id, PIN_KEY).map_err(|e| e.to_string())
    }

    fn read_project(&self, g: &Inner) -> Snapshot {
        let fail = |loaded: Loaded, why: LearnError| Snapshot { text: None, loaded, why: Some(why) };
        let (hash, text) = match file::read(&self.project_path) {
            Err(e) => return fail(unhonoured(format!("{PROJECT_LABEL}: {e}")), e),
            Ok(Read::Absent) => {
                let loaded = Loaded { honoured: true, ..Loaded::default() };
                return Snapshot { text: None, loaded, why: None };
            }
            Ok(Read::TooLarge) => {
                let msg = format!("{PROJECT_LABEL} is larger than 256 KiB; ignored");
                return fail(unhonoured(msg.clone()), LearnError::Parse(msg));
            }
            Ok(Read::Text { hash, text }) => (hash, text),
        };
        let parsed = match read_fail(PROJECT_LABEL, &text) {
            Ok(p) => p,
            Err(l) => {
                let msg = l.warnings.first().cloned().unwrap_or_default();
                return fail(l, LearnError::Parse(msg));
            }
        };
        let (honoured, mut warnings, why) = match self.pin_of(g) {
            Ok(Some(p)) if p == hash => (true, Vec::new(), None),
            Ok(Some(_)) => (
                false,
                vec![format!("{PROJECT_LABEL} changed outside teff; review it and run /permissions accept")],
                Some(LearnError::Unpinned),
            ),
            Ok(None) => (
                false,
                vec![format!("{PROJECT_LABEL} is not pinned (new or cloned); review it and run /permissions accept")],
                Some(LearnError::Unpinned),
            ),
            Err(e) => (
                false,
                vec![format!("{PROJECT_LABEL} cannot be verified ({e}); run /permissions accept")],
                Some(LearnError::Library(e)),
            ),
        };
        warnings.extend(parsed.warnings);
        Snapshot {
            text: Some(text),
            loaded: Loaded { honoured, records: parsed.records, warnings },
            why,
        }
    }

    fn read_global(&self) -> Result<Option<(String, Loaded)>, LearnError> {
        match file::read(&self.global_path)? {
            Read::Absent => Ok(None),
            Read::TooLarge => {
                let msg = format!("{GLOBAL_LABEL} is larger than 256 KiB");
                Err(LearnError::Parse(msg))
            }
            Read::Text { text, .. } => match read_fail(GLOBAL_LABEL, &text) {
                Ok(p) => {
                    let warnings = p.warnings.into_iter().map(|w| format!("{GLOBAL_LABEL}: {w}")).collect();
                    Ok(Some((text, Loaded { honoured: true, records: p.records, warnings })))
                }
                Err(l) => Err(LearnError::Parse(l.warnings.first().cloned().unwrap_or_default())),
            },
        }
    }

    fn load_global(&self) -> Loaded {
        match self.read_global() {
            Ok(Some((_, l))) => l,
            Ok(None) => Loaded { honoured: true, ..Loaded::default() },
            Err(e) => unhonoured(format!("{GLOBAL_LABEL} ignored: {e}")),
        }
    }

    fn refresh(&self, g: &mut Inner) {
        let st = stamp_of(&self.project_path);
        if g.project.stamp != Some(st) {
            let snap = self.read_project(g);
            g.project = Side { stamp: Some(st), loaded: snap.loaded };
        }
        let st = stamp_of(&self.global_path);
        if g.global.stamp != Some(st) {
            g.global = Side { stamp: Some(st), loaded: self.load_global() };
        }
    }

    fn pin_written(&self, g: &Inner, text: &str) -> Result<(), LearnError> {
        let lib = g.library.as_ref().map_err(|e| LearnError::Library(e.clone()))?;
        lib.pin(&self.project_id, PIN_KEY, &file::sha256_hex(text.as_bytes()))
            .map_err(|e| LearnError::Library(e.to_string()))
    }

    /// Rewrites the project file, then pins the bytes written.
    fn commit_project(&self, g: &mut Inner, text: Option<&str>, op: Op) -> Result<(), LearnError> {
        let new = file::rewrite(text, op, file::today()).map_err(LearnError::Parse)?;
        file::write_atomic(&self.project_path, &new)?;
        g.project.stamp = None;
        g.notes.clear();
        self.pin_written(g, &new)
    }

    pub fn lookup(&self, sig: &Signature) -> Option<Hit> {
        let mut g = self.lock();
        self.refresh(&mut g);
        let sides = [(Scope::Project, &g.project.loaded), (Scope::Global, &g.global.loaded)];
        let approved: Vec<(Scope, &Record)> = sides
            .iter()
            .filter(|(_, l)| l.honoured)
            .flat_map(|(s, l)| l.records.iter().map(move |r| (*s, r)))
            .filter(|(_, r)| r.state == EntryState::Approved)
            .collect();
        if let Some((scope, r)) = approved.iter().find(|(_, r)| r.sig == sig.exact) {
            return Some(Hit { level: Level::Exact, scope: *scope, id: r.id.clone() });
        }
        let general = sig.general.as_deref()?;
        if !matches!(sig.class, Learnable::ShellSafe | Learnable::WriteIn) {
            return None;
        }
        let mut support: Vec<(Scope, &Record)> = Vec::new();
        for (scope, r) in &approved {
            let shell = r.sig.starts_with("shell: ")
                && matches!(r.class.as_str(), "shell_safe" | "write_in");
            if shell
                && r.general.as_deref() == Some(general)
                && !support.iter().any(|(_, o)| o.sig == r.sig)
            {
                support.push((*scope, r));
            }
        }
        if support.len() < GENERALISE_AFTER {
            return None;
        }
        let (scope, r) = support[0];
        Some(Hit { level: Level::General, scope, id: r.id.clone() })
    }

    pub fn observe(&self, sig: &Signature, d: ApprovalDecision) -> Result<(), LearnError> {
        let mut g = self.lock();
        let snap = self.read_project(&g);
        g.project.stamp = None;
        if let Some(why) = snap.why {
            return Err(why);
        }
        let id = file::entry_id(&sig.exact);
        let existing = snap.loaded.records.iter().find(|r| r.id == id);
        if existing.is_some_and(|r| r.sig != sig.exact) {
            return Err(LearnError::Parse(format!("id {id} is used by another signature")));
        }
        if d == ApprovalDecision::Deny {
            if existing.is_none() {
                return Ok(());
            }
            return self.commit_project(&mut g, snap.text.as_deref(), Op::Delete(id));
        }
        let count = existing.map_or(0, |r| r.count).saturating_add(1);
        let was_approved = existing.is_some_and(|r| r.state == EntryState::Approved);
        let state = if d == ApprovalDecision::AllowAlways || was_approved || count >= PROMOTE_AFTER {
            EntryState::Approved
        } else {
            EntryState::Seen
        };
        let rec = Record {
            id,
            sig: sig.exact.clone(),
            general: sig.general.clone(),
            class: sig.class.as_str().to_string(),
            state,
            count,
            last: today_string(),
        };
        self.commit_project(&mut g, snap.text.as_deref(), Op::Put(rec))
    }

    pub fn entries(&self) -> Vec<Entry> {
        let mut g = self.lock();
        self.refresh(&mut g);
        let project = g.project.loaded.records.iter().map(|r| entry_of(r, Scope::Project));
        let global = g.global.loaded.records.iter().map(|r| entry_of(r, Scope::Global));
        project.chain(global).collect()
    }

    pub fn remove(&self, id: &str) -> Result<bool, LearnError> {
        let mut g = self.lock();
        let snap = self.read_project(&g);
        g.project.stamp = None;
        if snap.loaded.records.iter().any(|r| r.id == id) {
            if let Some(why) = snap.why {
                return Err(why);
            }
            self.commit_project(&mut g, snap.text.as_deref(), Op::Delete(id.to_string()))?;
            return Ok(true);
        }
        let Some((text, loaded)) = self.read_global()? else {
            return Ok(false);
        };
        if !loaded.records.iter().any(|r| r.id == id) {
            return Ok(false);
        }
        self.write_global(&mut g, Some(&text), Op::Delete(id.to_string()))?;
        Ok(true)
    }

    fn write_global(&self, g: &mut Inner, text: Option<&str>, op: Op) -> Result<(), LearnError> {
        let new = file::rewrite(text, op, file::today()).map_err(LearnError::Parse)?;
        file::write_atomic(&self.global_path, &new)?;
        g.global.stamp = None;
        Ok(())
    }

    pub fn copy_to_global(&self, id: &str) -> Result<bool, LearnError> {
        let mut g = self.lock();
        let snap = self.read_project(&g);
        g.project.stamp = None;
        let Some(src) = snap.loaded.records.iter().find(|r| r.id == id) else {
            return Ok(false);
        };
        if let Some(why) = snap.why {
            return Err(why);
        }
        let (text, count) = match self.read_global()? {
            Some((text, l)) => {
                let prior = l.records.iter().find(|r| r.id == id).map_or(0, |r| r.count);
                (Some(text), prior.max(src.count))
            }
            None => (None, src.count),
        };
        let rec = Record { state: EntryState::Approved, count, ..src.clone() };
        self.write_global(&mut g, text.as_deref(), Op::Put(rec))?;
        Ok(true)
    }

    pub fn accept_changed(&self) -> Result<usize, LearnError> {
        let mut g = self.lock();
        g.project.stamp = None;
        let text = match file::read(&self.project_path)? {
            Read::Absent => return Ok(0),
            Read::TooLarge => {
                return Err(LearnError::Parse(format!("{PROJECT_LABEL} is larger than 256 KiB")));
            }
            Read::Text { text, .. } => text,
        };
        let parsed = match read_fail(PROJECT_LABEL, &text) {
            Ok(p) => p,
            Err(l) => return Err(LearnError::Parse(l.warnings.first().cloned().unwrap_or_default())),
        };
        let new = file::rewrite(Some(&text), Op::Normalise, file::today()).map_err(LearnError::Parse)?;
        file::write_atomic(&self.project_path, &new)?;
        self.pin_written(&g, &new)?;
        g.notes = parsed.warnings.into_iter().map(|w| format!("dropped on accept: {w}")).collect();
        match file::parse(&new) {
            Ok(p) => Ok(p.records.len()),
            Err(_) => Err(LearnError::Parse("rewritten file does not parse".to_string())),
        }
    }

    pub fn warnings(&self) -> Vec<String> {
        let mut g = self.lock();
        self.refresh(&mut g);
        let mut out = g.project.loaded.warnings.clone();
        out.extend(g.global.loaded.warnings.iter().cloned());
        out.extend(g.notes.iter().cloned());
        out
    }
}
