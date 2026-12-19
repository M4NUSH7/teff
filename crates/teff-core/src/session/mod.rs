//! How a front end, including `teff run`, drives the engine: `prepare` the launch directory,
//! `open` a session, talk to it through the returned `FrontEnd`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use teff_provider::{Message, Part, Role as MsgRole};
use teff_store::{Db, Library, ProjectRef, StoreKind, StorePaths, TeffHome, new_id, now_ms, rows};

use crate::agent::{Agent, AgentSpec};
use crate::config::{self, Settings};
use crate::engine::{
    BuildInputs, EngineBuilder, EngineError, Launch, SessionState, Shared, enum_str,
};
use crate::facts::{Facts, codec};
use crate::index::CodeIndex;
use crate::models::RoleModels;
use crate::protocol::{self, FrontEnd, OutputStyle, PermissionMode, Role, SessionId};
use crate::tool::AgentInfo;

pub(crate) mod wire;

/// Everything `open` needs from the launch directory.
pub struct Prepared {
    pub home: TeffHome,
    pub project: ProjectRef,
    /// The state folder of the store.
    pub folder: PathBuf,
    pub paths: StorePaths,
    pub library: Library,
    pub settings: Settings,
    /// Where instruction files are looked for from.
    pub launch: PathBuf,
    /// Why this folder has no project store; `None` when it has one.
    pub no_store: Option<String>,
}

/// `TeffHome::resolve` + `ensure`, project discovery, library open and touch, config load.
pub fn prepare(launch_dir: &Path) -> Result<Prepared, EngineError> {
    prepare_in(TeffHome::resolve()?, launch_dir)
}

/// [`prepare`] with the global directory supplied by the caller (tests).
pub fn prepare_in(home: TeffHome, launch_dir: &Path) -> Result<Prepared, EngineError> {
    prepare_at(home, launch_dir, None)
}

fn prepare_at(home: TeffHome, launch_dir: &Path, store: Option<StorePaths>) -> Result<Prepared, EngineError> {
    home.ensure()?;
    let project = teff_store::project::discover(launch_dir)?;
    let library = Library::open(&home)?;
    let launch = teff_store::project::canonical(launch_dir)?;
    let (project, settings, paths, no_store) = match store {
        Some(paths) => {
            library.touch(&project)?;
            let (settings, _) = config::load_with_sources(&home, &project, &library, &launch)?;
            (project, settings, paths, None)
        }
        None => {
            let (pre, _) = config::load_with_sources(&home, &project, &library, &launch)?;
            let max_files = pre.config.index.max_files as usize;
            let located = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                teff_store::project::locate(launch_dir, &home, max_files)
            }))
            .unwrap_or_else(|_| {
                Ok(teff_store::project::Location::Store(teff_store::project::Located {
                    paths: StorePaths::at(project.root.join(".teff").join("state")),
                    id: project.id.clone(),
                    linked_worktree: false,
                }))
            });
            let (project, paths, no_store) = match located? {
                teff_store::project::Location::Store(found) => (
                    ProjectRef { id: found.id, ..project },
                    found.paths,
                    None,
                ),
                teff_store::project::Location::NoStore { reason, paths } => {
                    (teff_store::project::without_store(project), paths, Some(reason))
                }
            };
            if no_store.is_some() {
                library.touch_without_store(&project)?;
            } else {
                library.touch(&project)?;
            }
            let (settings, _) = config::load_with_sources(&home, &project, &library, &launch)?;
            (project, settings, paths, no_store)
        }
    };
    let folder = paths.state().to_path_buf();
    // [SOT:store:session-paths] The session opens the state folder and paths that locate returned.
    Ok(Prepared {
        home,
        project,
        folder,
        paths,
        library,
        settings,
        launch,
        no_store,
    })
}

/// [`prepare_in`] with the store at `paths`; the registry still learns the project.
pub fn prepare_with(home: TeffHome, launch_dir: &Path, paths: StorePaths) -> Result<Prepared, EngineError> {
    for dir in [paths.blobs(), paths.handoffs()] {
        std::fs::create_dir_all(&dir)
            .map_err(|e| EngineError::Build(format!("cannot create {}: {e}", dir.display())))?;
    }
    prepare_at(home, launch_dir, Some(paths))
}

/// Copies the memory database and the handoffs of a store into `into`, replacing an older export.
pub fn export_store(from: &StorePaths, into: &Path) -> Result<(), EngineError> {
    let src_db = from.memory_db();
    if !src_db.is_file() {
        let folder = from.state().display();
        return Err(EngineError::Build(format!("nothing to export: no store in {folder}")));
    }
    std::fs::create_dir_all(into)
        .map_err(|e| EngineError::Build(format!("cannot create {}: {e}", into.display())))?;
    let dest_db = teff_store::memory_db(into);
    if dest_db.exists() {
        std::fs::remove_file(&dest_db)
            .map_err(|e| EngineError::Build(format!("cannot remove {}: {e}", dest_db.display())))?;
    }
    let conn = rusqlite::Connection::open(&src_db)
        .map_err(|e| EngineError::Build(format!("failed opening {}: {e}", src_db.display())))?;
    let dest_str = dest_db.to_string_lossy().into_owned();
    conn.execute("VACUUM INTO ?1", [&dest_str])
        .map_err(|e| EngineError::Build(format!("VACUUM INTO failed: {e}")))?;
    let src_handoffs = from.handoffs();
    let dest_handoffs = into.join("handoffs");
    if src_handoffs.is_dir() {
        std::fs::create_dir_all(&dest_handoffs)
            .map_err(|e| EngineError::Build(format!("cannot create {}: {e}", dest_handoffs.display())))?;
        let entries = std::fs::read_dir(&src_handoffs)
            .map_err(|e| EngineError::Build(format!("cannot read {}: {e}", src_handoffs.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let dest = dest_handoffs.join(entry.file_name());
                std::fs::copy(&path, &dest)
                    .map_err(|e| EngineError::Build(format!("cannot copy {}: {e}", path.display())))?;
            }
        }
    }
    Ok(())
}

/// Removes a project's registry row, and its store when `delete_data` is set.
pub fn remove_project(library: &Library, name_or_id: &str, delete_data: bool) -> Result<(), EngineError> {
    let row = library
        .get(name_or_id)?
        .ok_or_else(|| EngineError::Build(format!("project '{name_or_id}' not found")))?;
    if delete_data {
        let state = library.store_dir(&row.path);
        if let Err(e) = std::fs::remove_dir_all(&state)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(EngineError::Build(format!("cannot remove {}: {e}", state.display())));
        }
    }
    library.remove(&row.id)?;
    Ok(())
}

/// The warning for a store that lies in a folder another program copies.
pub fn synced_warning(store: &Path) -> Option<&'static str> {
    let parts: Vec<String> = store
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let named = parts
        .iter()
        .any(|p| matches!(p.as_str(), "OneDrive" | "Dropbox" | "Google Drive" | "iCloudDrive"));
    let mobile = parts
        .windows(2)
        .any(|w| w[0].as_str() == "Library" && w[1].as_str() == "Mobile Documents");
    (named || mobile).then_some("the store is in a synced folder: a sync during a write can damage it")
}

impl Prepared {
    /// Pins the project's trusted surface, then reloads the settings.
    pub fn approve_trust(&mut self) -> Result<(), EngineError> {
        if let Some(hash) = config::trust_hash(&self.project.root) {
            config::approve(&self.library, &self.project, &hash)?;
        }
        let (settings, _) =
            config::load_with_sources(&self.home, &self.project, &self.library, &self.launch)?;
        self.settings = settings;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Approvals {
    /// Ask the front end.
    #[default]
    Interactive,
    /// Headless: an ask becomes a denial.
    DenyAll,
}

/// A one-shot edit of the engine builder.
pub type BuilderFn = Box<dyn FnOnce(&mut EngineBuilder) + Send>;

#[derive(Default)]
pub struct SessionOptions {
    pub resume: Option<SessionId>,
    pub approvals: Approvals,
    pub mode: Option<PermissionMode>,
    pub style: Option<OutputStyle>,
    /// Applied after the wiring list; tests replace models, tools and policy here.
    pub builder: Option<BuilderFn>,
}

pub struct SessionHandle {
    join: tokio::task::JoinHandle<Result<(), EngineError>>,
    /// The background code-index build; it holds the project database until it returns.
    index: Option<tokio::task::JoinHandle<()>>,
    /// Told to stop when the session ends, so the build ends at its next file boundary.
    stopper: Option<Arc<CodeIndex>>,
    /// The history reader thread; it holds the index and the code database until it returns.
    history: Option<std::thread::JoinHandle<()>>,
    /// The session's database; `wait` drops it off the runtime so the file closes before `wait` returns.
    db: Arc<Db>,
    /// The code index's database, closed the same way.
    code: Option<Arc<Db>>,
}

impl SessionHandle {
    /// Returns once the engine is done and the index build and the history reader have stopped.
    pub async fn wait(self) -> Result<(), EngineError> {
        if let Some(index) = &self.stopper {
            index.request_stop();
        }
        let ended = self
            .join
            .await
            .map_err(|e| EngineError::Internal(format!("the engine task failed: {e}")));
        if let Some(index) = self.index {
            let _ = index.await;
        }
        if let Some(reader) = self.history {
            let _ = tokio::task::spawn_blocking(move || reader.join()).await;
        }
        let (db, code) = (self.db, self.code);
        let _ = tokio::task::spawn_blocking(move || drop((db, code))).await;
        ended?
    }
}

/// Opens (or resumes) a session and starts its engine task. Must be called inside a tokio
/// runtime. Trust is the front end's step: it checks `settings.trust` before `open` and calls
/// `approve_trust` after the user agrees; headless runs never approve.
pub fn open(p: Prepared, o: SessionOptions) -> Result<(FrontEnd, SessionHandle), EngineError> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| EngineError::Build("a session must be opened inside a tokio runtime".into()))?;
    let db = Arc::new(Db::open_as(&p.paths.memory_db(), StoreKind::Memory)?);
    let facts = Arc::new(Facts::new(db.clone()));

    let (front, engine) = protocol::channel(256);
    let mut b = EngineBuilder::new();
    b.put(Arc::new(crate::jobs::Jobs::new(engine.events.clone())));
    b.db = Some(db.clone());
    b.facts = Some(facts.clone());
    let cfg = &p.settings.config.index;
    let opts = crate::index::IndexOptions { exclude: cfg.exclude.clone(), languages: cfg.languages.clone() };
    let (max_files, is_git) = (cfg.max_files, p.project.is_git);
    let on_touch = cfg.when == "touch";
    // The file count walks the folder, so it runs in the background task, not here.
    let (code, rebuilt) = match crate::index::open_code(&p.paths) {
        Ok(store) => (Some(store.db), store.rebuilt),
        Err(e) => {
            log_index_error(&db, format!("code index unavailable: {e}"));
            (None, false)
        }
    };
    let (index, mut index_note) = match &code {
        Some(code) => open_index_with(code, &p.project, cfg.enabled, 0, std::env::home_dir().as_deref(), opts),
        None => (None, None),
    };
    b.index = index.clone();
    if let Some(i) = &index {
        i.set_error_log(db.clone());
        i.set_typed_ids(cfg.typed_ids);
        i.set_is_git(is_git);
        match crate::index::parse_cache::ParseCache::open(&p.home.library().join("parse-cache.db")) {
            Ok(cache) => i.set_parse_cache(Arc::new(cache)),
            Err(e) => log_index_error(&db, format!("parse cache unavailable: {e}")),
        }
        if let Err(e) = i.arm_fill(on_touch) {
            log_index_error(&db, format!("code index fill state failed: {e}"));
        }
        if on_touch {
            index_note = Some("index: idle until a file is used".into());
        }
    }
    let build_db = db.clone();
    let held = db.clone();
    let held_code = code.clone();
    wire::assemble(&mut b, &p);
    if let Some(f) = o.builder {
        f(&mut b);
    }
    let history = history_start(&b, &p, index.as_ref(), &db);

    let Prepared {
        home,
        project,
        folder,
        library,
        settings,
        no_store,
        ..
    } = p;
    let settings = Arc::new(settings);
    let models: Arc<dyn crate::models::Models> = match b.take_models() {
        Some(m) => m,
        None => Arc::new(
            RoleModels::new(settings.clone(), &home.cache())
                .map_err(|e| EngineError::Build(e.to_string()))?,
        ),
    };
    // The kernel's gate holds a model change made during a run until a checkpoint.
    let models: Arc<dyn crate::models::Models> = if settings.workflow.kernel.enabled {
        let gate = Arc::new(crate::kernel::model_gate::ModelGate::new(models));
        b.put(gate.clone());
        gate
    } else {
        models
    };
    let built = b.finish(BuildInputs {
        models,
        facts,
        db,
        settings: settings.clone(),
        root: project.root.clone(),
        folder,
    })?;

    let style = o
        .style
        .unwrap_or_else(|| style_of(settings.config.general.output_style));
    let begun = begin(&built.shared, &project, style, o.resume, None)?;
    let lease_note = begun
        .resumed
        .then(|| crate::kernel::lease::clear_stale(&built.shared.db, &built.shared.settings, &begun.session.0))
        .flatten();
    let branch = read_branch(&project.root);
    let launch = Launch {
        built,
        state: SessionState {
            agent: begun.agent,
            style: begun.style.unwrap_or(style),
            session: begun.session,
            turn: begun.last_turn,
            library,
            project,
            start_context: Vec::new(),
        },
        approvals: o.approvals,
        resumed: begun.resumed,
        branch,
        requested_mode: o.mode,
    };
    if rebuilt {
        let _ = engine.events.try_send(protocol::Event::StatusNote { key: "index".into(), text: "rebuilding the code index".into() });
    }
    if let Some(text) = index_note {
        let _ = engine.events.try_send(protocol::Event::StatusNote { key: "index".into(), text });
    }
    if let Some(text) = lease_note {
        let _ = engine.events.try_send(protocol::Event::StatusNote { key: "lease".into(), text });
    }
    if let Some(reason) = no_store {
        let text = format!(
            "No project store here ({reason}); open teff in a project folder to keep memory with it"
        );
        let _ = engine.events.try_send(protocol::Event::StatusNote { key: "store".into(), text });
    }
    let notes = engine.events.clone();
    let run = crate::engine::run(launch, engine.ops, engine.events);
    let ends = index.clone();
    let join = tokio::spawn(async move {
        let ended = run.await;
        // The history reader holds an events sender, so it has to stop for the channel to close.
        if let Some(index) = &ends {
            index.request_stop();
        }
        ended
    });
    let history = history.and_then(crate::history::start);
    let stopper = index.clone();
    let build = index.zip(code).map(|(i, code)| {
        let start = if on_touch { fill_index } else { build_index };
        start(i, build_db, code, max_files, is_git, notes)
    });
    Ok((front, SessionHandle { join, index: build, stopper, history, db: held, code: held_code }))
}

/// The history reader's inputs, with the project store attached to the index.
fn history_start(b: &crate::engine::EngineBuilder, p: &Prepared, index: Option<&Arc<CodeIndex>>, memory: &Arc<Db>) -> Option<crate::history::Start> {
    let index = index?.clone();
    index.attach_memory(memory.clone());
    let config = &p.settings.config;
    let asker = b.get::<crate::gate::GateBridge>().map(|g| g.asker().clone());
    let (cfg, yes_above) = (config.history.reasons.clone(), config.judge.unsure_high);
    let (held, memory) = (index.clone(), memory.clone());
    let after_scan: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if let Err(e) = crate::history::reasons::pass(&memory, held.db(), asker.as_deref(), &cfg, yes_above) {
            log_index_error(&memory, format!("commit reasons failed: {e}"));
        }
    });
    Some(crate::history::Start { index, on: config.index.history.on.clone(), after_scan: Some(after_scan) })
}

pub(crate) struct Begun {
    pub agent: Agent,
    pub session: SessionId,
    pub last_turn: u32,
    pub resumed: bool,
    /// The style stored on a resumed session.
    pub style: Option<OutputStyle>,
}

/// Creates a session row and its agent, or loads `resume` and rebuilds its history.
pub(crate) fn begin(
    shared: &Arc<Shared>,
    project: &ProjectRef,
    style: OutputStyle,
    resume: Option<SessionId>,
    handoff_from: Option<&SessionId>,
) -> Result<Begun, EngineError> {
    let role = Role::Orchestrator;
    let (session, history, last_turn, resumed) = match resume {
        Some(id) => {
            let key = id.0.clone();
            let (row, msgs) = shared.db.read(|c| {
                let row = rows::session(c, &key)?;
                let msgs = rows::messages(c, &key)?;
                Ok((row, msgs))
            })?;
            let row = row.ok_or_else(|| teff_store::StoreError::NotFound(id.0.clone()))?;
            let mut history = Vec::new();
            let mut last_turn = 0;
            for m in msgs {
                last_turn = last_turn.max(m.turn as u32);
                let role = match m.role.as_str() {
                    "user" => MsgRole::User,
                    "assistant" => MsgRole::Assistant,
                    "tool" => MsgRole::Tool,
                    _ => continue,
                };
                let parts = match (&m.blocks, &m.content) {
                    (Some(blocks), _) => codec::from_blocks(blocks, &shared.folder).map_err(|e| {
                        EngineError::Internal(format!("message {} cannot be read: {e}", m.id))
                    })?,
                    (None, Some(text)) => vec![Part::Text(text.clone())],
                    (None, None) => continue,
                };
                history.push(Message { role, parts });
            }
            let ended = id.0.clone();
            shared.db.submit(move |tx| {
                tx.execute("UPDATE sessions SET ended_at = NULL WHERE id = ?1", (ended,))?;
                Ok(())
            });
            (id, (history, Some(row.output_style)), last_turn, true)
        }
        None => {
            let id = SessionId(new_id());
            let now = now_ms();
            let row = rows::Session {
                id: id.0.clone(),
                parent_id: None,
                role: enum_str(&role),
                agent_name: None,
                provider: None,
                model: None,
                title: None,
                mode: enum_str(&shared.mode()),
                output_style: enum_str(&style),
                created_at: now,
                updated_at: now,
                ended_at: None,
                handoff_from: handoff_from.map(|id| id.0.clone()),
                handoff_doc: None,
            };
            shared.db.write(move |tx| rows::insert_session(tx, &row))?;
            (id, (Vec::new(), None), 0, false)
        }
    };
    let (history, stored_style) = history;
    let style_used = stored_style
        .and_then(|s| serde_json::from_value::<OutputStyle>(serde_json::Value::String(s)).ok())
        .filter(|_| resumed);

    let info = AgentInfo {
        role,
        depth: 0,
        writes: true,
        mcp: shared
            .settings
            .workflow
            .mcp
            .get(&enum_str(&role))
            .cloned()
            .unwrap_or_default(),
        skills: None,
    };
    let (tools, duplicate) = shared.tools_for(&info);
    if let Some(name) = duplicate {
        return Err(EngineError::Build(format!("two tools are named `{name}`")));
    }
    let sinfo = shared.session_info(&session, role, style_used.unwrap_or(style));
    let prefix = shared.prefix_for(&sinfo, &tools);
    let spec = AgentSpec {
        role,
        info,
        session: session.clone(),
        agent: None,
        write_set: None,
    };
    let mut agent = Agent::new(spec, prefix, tools, shared.clone());
    agent.restore_history(history);
    let _ = project;
    Ok(Begun {
        agent,
        session,
        last_turn,
        resumed,
        style: style_used,
    })
}

/// The protocol's output style for a configured one.
pub fn style_of(s: config::OutputStyle) -> OutputStyle {
    match s {
        config::OutputStyle::Efficient => OutputStyle::Efficient,
        config::OutputStyle::Descriptive => OutputStyle::Descriptive,
    }
}

/// The branch from `.git/HEAD`, following a `.git` file (a worktree) to its git directory.
/// No `git` call. `None` for a detached HEAD or no repository.
pub fn read_branch(root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
        let target = Path::new(target);
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            root.join(target)
        }
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
}

// [SOT:index:guard] Opens the index unless the guard refuses; returns it and the one-line user note.
pub fn open_index(
    db: &Arc<Db>,
    project: &ProjectRef,
    enabled: bool,
    max_files: u64,
    home: Option<&Path>,
) -> (Option<Arc<CodeIndex>>, Option<String>) {
    open_index_with(db, project, enabled, max_files, home, crate::index::IndexOptions::default())
}

/// [`open_index`] with the `[index]` exclude globs and language list.
pub fn open_index_with(
    db: &Arc<Db>,
    project: &ProjectRef,
    enabled: bool,
    max_files: u64,
    home: Option<&Path>,
    opts: crate::index::IndexOptions,
) -> (Option<Arc<CodeIndex>>, Option<String>) {
    match crate::index::check_root(&project.root, project.is_git, enabled, max_files, home) {
        crate::index::Verdict::Skip { state, reason, note } => {
            crate::index::record_state(db, state, reason);
            return (None, Some(note));
        }
        crate::index::Verdict::Index => {}
    }
    match CodeIndex::open_with(db.clone(), project.root.clone(), opts) {
        Ok(i) => (Some(Arc::new(i)), None),
        Err(e) => {
            log_index_error(db, format!("code index unavailable: {e}"));
            (None, None)
        }
    }
}

/// Counts the folder's files, then builds the index in the background; `wait` stops it at a file boundary.
fn build_index(
    index: Arc<CodeIndex>,
    db: Arc<Db>,
    code: Arc<Db>,
    max_files: u64,
    is_git: bool,
    notes: tokio::sync::mpsc::Sender<protocol::Event>,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        // The sender goes before the build so a closed channel is not held open by it.
        if !admit_count(&index, &code, max_files, is_git, notes) {
            return;
        }
        if let Err(e) = index.ensure() {
            log_index_error(&db, format!("code index build failed: {e}"));
        }
    })
}

/// The file-count guard: false when the folder is too large, after turning the index off and saying so.
fn admit_count(
    index: &CodeIndex,
    db: &Db,
    max_files: u64,
    is_git: bool,
    notes: tokio::sync::mpsc::Sender<protocol::Event>,
) -> bool {
    let crate::index::Verdict::Skip { state, reason, note } = crate::index::check_count(index.root(), is_git, max_files) else {
        return true;
    };
    index.disable();
    crate::index::record_state(db, state, reason);
    let _ = notes.try_send(protocol::Event::StatusNote { key: "index".into(), text: note });
    false
}

/// How often the fill looks for the first use and for the end of a turn.
const FILL_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// Files the fill reads between two looks at the gate.
const FILL_STEP: usize = 32;

/// `index.when = "touch"`: waits for the first use of a file, then fills the index while no turn runs.
fn fill_index(
    index: Arc<CodeIndex>,
    db: Arc<Db>,
    code: Arc<Db>,
    max_files: u64,
    is_git: bool,
    notes: tokio::sync::mpsc::Sender<protocol::Event>,
) -> tokio::task::JoinHandle<()> {
    // An async task: one that waits for a first use must not hold up a runtime shutdown.
    tokio::spawn(async move {
        let counted = index.clone();
        let admitted = tokio::task::spawn_blocking(move || admit_count(&counted, &code, max_files, is_git, notes));
        if !matches!(admitted.await, Ok(true)) {
            return;
        }
        while !index.touched() {
            if index.stop_requested() {
                return;
            }
            tokio::time::sleep(FILL_POLL).await;
        }
        if let Err(e) = fill(&index).await {
            log_index_error(&db, format!("code index fill failed: {e}"));
            if let Err(e) = off_runtime(&index, CodeIndex::fill_failed).await {
                log_index_error(&db, format!("code index fill state failed: {e}"));
            }
        }
    })
}

/// Walks first, then reads the plan step by step, each step only between turns.
async fn fill(index: &Arc<CodeIndex>) -> Result<(), String> {
    let plan = off_runtime(index, CodeIndex::fill_plan).await?;
    for step in plan.chunks(FILL_STEP) {
        if !idle(index).await {
            break;
        }
        let step = step.to_vec();
        off_runtime(index, move |i| i.fill_step(step)).await?;
    }
    if idle(index).await {
        off_runtime(index, CodeIndex::fill_finish).await
    } else {
        off_runtime(index, |i| i.fill_state("partial")).await
    }
}

/// Waits out a running turn; false once the index was asked to stop.
async fn idle(index: &CodeIndex) -> bool {
    while index.gate().busy() && !index.stop_requested() {
        tokio::time::sleep(FILL_POLL).await;
    }
    !index.stop_requested()
}

async fn off_runtime<T: Send + 'static>(
    index: &Arc<CodeIndex>,
    work: impl FnOnce(&CodeIndex) -> crate::index::Result<T> + Send + 'static,
) -> Result<T, String> {
    let index = index.clone();
    tokio::task::spawn_blocking(move || work(&index))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

fn log_index_error(db: &Db, message: String) {
    let row = rows::ErrorRow {
        id: new_id(),
        session_id: None,
        kind: "internal".into(),
        code: Some("index".into()),
        message,
        context: None,
        created_at: now_ms(),
    };
    db.submit(move |tx| rows::insert_error(tx, &row));
}
