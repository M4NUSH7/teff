//! Source-of-truth keywords (plan section 26): the closed vocabulary in `.teff/sot.toml`, its
//! block in every prompt, `[SOT:KEYWORD]` tags checked on every write, path assignment, the
//! `sot:` search filter, the `/sot` editor and `sot_propose`, the agent's only way to add a
//! keyword.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use teff_store::{Db, new_id, now_ms, rows};

use crate::context::{PrefixPart, PrefixSlot, SessionInfo};
use crate::engine::EngineBuilder;
use crate::session::Prepared;

mod assign;
mod check;
mod counts;
mod editor;
mod file;
mod filter;
mod propose;
mod vocab;

pub use assign::{AssignItem, ItemKind, KeywordOracle};
pub use check::{CheckHook, HEAD_LINES, Violation, apply_edit, check_write, deny_reason, needs_tag, tags_in};
pub use counts::{Usage, tagged_files, untagged, untagged_counts, usage};
pub use editor::{INIT_MENU, RENAME_MENU, SOT_MENU, SotCommand};
pub use filter::SotFilter;
pub use propose::{ProposeTool, ProposeTools};
pub use vocab::{Keyword, MAX_DESCRIPTION, SotSettings, Vocabulary, check_description, check_name, compile};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SotError {
    /// Where in `sot.toml` the file is wrong.
    #[error(".teff/sot.toml line {line}, column {column}: {message}")]
    File { line: u32, column: u32, message: String },
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(String),
    #[error(".teff/sot.toml did not load; fix the file before changing the vocabulary")]
    Broken,
}

/// A file's tags as read at (modified, length).
type Scan = (SystemTime, u64, Vec<String>);

/// The session's vocabulary and what reads it. `install` puts one in the builder's slots.
pub struct SotState {
    root: PathBuf,
    vocab: RwLock<Vocabulary>,
    oracle: RwLock<Option<Arc<dyn KeywordOracle>>>,
    db: Option<Arc<Db>>,
    warning: Option<String>,
    /// Tags per file, by path, for the `sot:` filter.
    scans: Mutex<HashMap<PathBuf, Scan>>,
}

impl SotState {
    pub fn new(root: PathBuf, vocab: Vocabulary, db: Option<Arc<Db>>, warning: Option<String>) -> Self {
        SotState {
            root,
            vocab: RwLock::new(vocab),
            oracle: RwLock::new(None),
            db,
            warning,
            scans: Mutex::new(HashMap::new()),
        }
    }

    /// Loads `<root>/.teff/sot.toml`; a file that does not load is an empty vocabulary that is
    /// never saved over it, with the error as the warning.
    pub fn load(root: PathBuf, db: Option<Arc<Db>>) -> Self {
        match Vocabulary::load(&root) {
            Ok(v) => Self::new(root, v, db, None),
            Err(e) => {
                let warning = format!("{e}; the vocabulary is empty until it is fixed");
                Self::new(root, Vocabulary::broken(), db, Some(warning))
            }
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn db(&self) -> Option<&Arc<Db>> {
        self.db.as_ref()
    }

    /// The load error, when `sot.toml` did not load.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// A copy of the vocabulary as it is now.
    pub fn snapshot(&self) -> Vocabulary {
        self.vocab.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn is_active(&self, name: &str) -> bool {
        self.vocab.read().unwrap_or_else(|p| p.into_inner()).is_active(name)
    }

    /// Applies `f` to a copy, saves it, then makes it current; nothing changes on an error.
    pub fn update<T>(&self, f: impl FnOnce(&mut Vocabulary) -> Result<T, SotError>) -> Result<T, SotError> {
        let mut guard = self.vocab.write().unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        let out = f(&mut next)?;
        next.save(&self.root)?;
        *guard = next;
        Ok(out)
    }

    /// Re-reads `sot.toml` (after `/sot r` wrote it alongside the tags).
    pub fn replace(&self, v: Vocabulary) {
        *self.vocab.write().unwrap_or_else(|p| p.into_inner()) = v;
    }

    pub fn set_oracle(&self, o: Arc<dyn KeywordOracle>) {
        *self.oracle.write().unwrap_or_else(|p| p.into_inner()) = Some(o);
    }

    pub(crate) fn oracle(&self) -> Option<Arc<dyn KeywordOracle>> {
        self.oracle.read().unwrap_or_else(|p| p.into_inner()).clone().filter(|o| o.ready())
    }

    /// The tags in the file at `abs`, read again only when its size or time changed.
    pub(crate) fn file_tags(&self, abs: &Path) -> Vec<String> {
        let Ok(meta) = std::fs::metadata(abs) else {
            return Vec::new();
        };
        let stamp = (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len());
        let mut scans = self.scans.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((t, n, tags)) = scans.get(abs)
            && (*t, *n) == stamp
        {
            return tags.clone();
        }
        let tags = counts::read_tags(abs);
        scans.insert(abs.to_path_buf(), (stamp.0, stamp.1, tags.clone()));
        tags
    }

    /// An `errors` row (`kind = 'internal'`, `code = 'sot'`).
    pub(crate) fn log(&self, message: String) {
        let Some(db) = &self.db else { return };
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: None,
            kind: "internal".into(),
            code: Some("sot".into()),
            message,
            context: None,
            created_at: now_ms(),
        };
        db.submit(move |tx| rows::insert_error(tx, &row));
    }
}

/// The `SotState` that `install` put in the builder.
pub fn current(b: &EngineBuilder) -> Option<Arc<SotState>> {
    b.get::<SotState>()
}

/// Block 4, order 20: the active keywords, in name order. Rendered at session open and on a
/// prefix rebuild only (cache rule), so an edit shows from the next session.
pub struct VocabularyPart {
    state: Arc<SotState>,
}

impl VocabularyPart {
    pub fn new(state: Arc<SotState>) -> Self {
        VocabularyPart { state }
    }
}

/// The prompt block for `v`; `None` when no keyword is active.
pub fn prompt_block(v: &Vocabulary) -> Option<String> {
    let mut active: Vec<&Keyword> = v.active().collect();
    if active.is_empty() {
        return None;
    }
    active.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out =
        String::from("vocabulary (tag files with [SOT:KEYWORD]; use these words, not synonyms):");
    for k in active {
        out.push('\n');
        out.push_str(&format!("{}: {}", k.name, k.description));
    }
    Some(out)
}

impl PrefixPart for VocabularyPart {
    fn slot(&self) -> PrefixSlot {
        PrefixSlot::Project
    }

    fn order(&self) -> u16 {
        20
    }

    fn render(&self, s: &SessionInfo) -> Option<String> {
        if !s.settings.config.harness.prompt.sot {
            return None;
        }
        prompt_block(&self.state.snapshot())
    }
}

/// The wiring line: loads the vocabulary (a load error is logged and shown by `/sot`),
/// registers the prompt block, the check hook, the `sot:` filter, `sot_propose`, `/sot`, and
/// puts the `SotState` in the slots.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let state = Arc::new(SotState::load(p.project.root.clone(), b.db().cloned()));
    if let Some(w) = state.warning() {
        state.log(w.to_string());
    }
    b.prefix_part(Arc::new(VocabularyPart::new(state.clone())));
    b.hook(Arc::new(CheckHook::new(state.clone())));
    if let Some(tools) = b.get::<crate::tools::BuiltinTools>() {
        tools.search_filter(Arc::new(SotFilter::new(state.clone())));
    }
    b.tools(Arc::new(ProposeTools::new(state.clone())));
    if let Some(registry) = b.get::<crate::commands::Registry>() {
        registry.register(Arc::new(SotCommand::new(state.clone())));
    }
    b.put(state);
}
