//! Skills that cost almost nothing until they apply (proposal 8, plan 12 and 16): a short index
//! in the cached prefix, full descriptions matched against each prompt, bodies loaded on
//! trigger, references on demand; plus the role definitions subagents start from.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use teff_gate::ask::Asker;
use teff_store::{Library, ProjectRef, TeffHome};

use crate::engine::{EngineBuilder, Shared};
use crate::protocol::SessionId;
use crate::session::Prepared;

pub mod bundled;
mod commands;
mod frontmatter;
mod index;
mod log;
mod matcher;
mod roles;
mod tool;
pub mod triggers;

pub use commands::{SKILLS_COMMAND, SKILLS_MENU, SkillCommand, SkillsCommand};
pub use index::{INDEX_HEADER, IndexPart};
pub use log::{How, InvocationLog, Usage, usage};
pub use matcher::{Armed, BODY_TOKENS, CANDIDATES, SkillMatcher};
pub use roles::{RoleDef, RoleDefs};
pub use tool::{SKILL_TOOL, SkillTools};

/// The project setting that holds the JSON list of disabled skill names.
pub const DISABLED_KEY: &str = "skills.disabled";

/// Most words of an index hook.
pub const HOOK_WORDS: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invocation {
    /// The harness may load the body when the judge picks the skill.
    Auto,
    /// Only the user (`/name`) or the model's `skill` call loads it.
    User,
}

impl Invocation {
    pub fn as_str(self) -> &'static str {
        match self {
            Invocation::Auto => "auto",
            Invocation::User => "user",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The global directory's `skills/` (`~/.teff/skills`).
    Global,
    /// `<root>/.teff/skills/`.
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// At most [`HOOK_WORDS`] words.
    pub hook: String,
    pub invocation: Invocation,
    /// Invocable as `/<name>`.
    pub command: bool,
    pub dir: PathBuf,
    pub body: String,
    /// SHA-256 of `SKILL.md`, hex.
    pub hash: String,
    pub scope: Scope,
    /// Globs of the files whose use loads the skill at the next turn start; empty when the key is absent.
    pub paths: Vec<String>,
    /// Stage names whose start loads the skill at the next turn start; empty when the key is absent.
    pub stages: Vec<String>,
}

impl Skill {
    /// What loading shows the model: the directory on the first line, then the body.
    pub fn loaded(&self) -> String {
        format!("directory: {}\n{}", self.dir.display(), self.body)
    }
}

/// The discovered set, which of it is enabled, and the in-memory FTS5 table over the enabled.
pub struct Skills {
    all: BTreeMap<String, Skill>,
    /// Project skills with no pin or a changed hash: listed, never loaded or matched.
    awaiting: BTreeMap<String, Skill>,
    disabled: BTreeSet<String>,
    fts: Option<Mutex<Connection>>,
}

impl Skills {
    /// Two folders in precedence order; malformed skills warn, and disabled names stay discovered.
    /// A project folder that is also a user-level folder is read once, as global.
    pub fn load(home: &TeffHome, root: &Path, disabled: &[String]) -> (Self, Vec<String>) {
        Self::load_with(home, root, disabled, None)
    }

    /// [`Skills::load`] where a project skill loads only when its hash is pinned for the project.
    pub fn load_pinned(home: &TeffHome, root: &Path, disabled: &[String], library: &Library, project_id: &str) -> (Self, Vec<String>) {
        Self::load_with(home, root, disabled, Some((library, project_id)))
    }

    fn load_with(home: &TeffHome, root: &Path, disabled: &[String], pins: Option<(&Library, &str)>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut all = BTreeMap::new();
        let mut awaiting = BTreeMap::new();
        // Bundled skills go in first, so a folder skill of the same name replaces them.
        for (name, text) in bundled::skills() {
            match parse(&home.skills().join(name), text, text.as_bytes(), Scope::Global, crate::sha::sha256_hex) {
                Ok(skill) => {
                    all.insert(skill.name.clone(), skill);
                }
                Err(why) => warnings.push(format!("bundled skill {name}: {why}")),
            }
        }
        // [SOT:skills:folders] teff's own folders only: ~/.teff/skills, then <project>/.teff/skills
        let folders = [(home.skills(), Scope::Global), (root.join(".teff").join("skills"), Scope::Project)];
        let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        };
        for (folder, scope) in &folders {
            if *scope == Scope::Project && folders.iter().any(|(other, s)| *s == Scope::Global && same(other, folder)) {
                continue;
            }
            // [SOT:skills:memo] only the global folder may skip hashing; a project skill is hashed in full for every pin comparison
            let mut memo = pins.filter(|_| *scope == Scope::Global).map(|(library, project_id)| Memo::read(library, project_id, folder));
            let found = discover(folder, *scope, &mut warnings, memo.as_mut());
            if let (Some(memo), Some((library, project_id))) = (memo, pins) {
                memo.save(library, project_id);
            }
            let Some((library, project_id)) = pins.filter(|_| *scope == Scope::Project) else {
                all.extend(found);
                continue;
            };
            // [SOT:skills:trust] a project skill loads only when its hash is the pinned one
            for (name, skill) in found {
                if is_trusted(library, project_id, &skill) {
                    all.insert(name, skill);
                } else {
                    awaiting.insert(name, skill);
                }
            }
        }
        let disabled: BTreeSet<String> = disabled.iter().filter(|d| all.contains_key(*d)).cloned().collect();
        let fts = build_fts(all.values().filter(|s| !disabled.contains(&s.name)));
        (Skills { all, awaiting, disabled, fts }, warnings)
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.all.get(name).filter(|s| !self.disabled.contains(&s.name))
    }

    /// Every discovered skill in name order, disabled ones included.
    pub fn all(&self) -> impl Iterator<Item = &Skill> {
        self.all.values()
    }

    /// Project skills waiting for the user's trust, in name order.
    pub fn awaiting(&self) -> impl Iterator<Item = &Skill> {
        self.awaiting.values()
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Enabled skills in name order.
    pub fn enabled(&self) -> impl Iterator<Item = &Skill> {
        self.all.values().filter(|s| !self.disabled.contains(&s.name))
    }

    /// Up to `n` enabled skills for `prompt`: BM25 over name and full description, using the
    /// keyword rule of memory retrieval.
    pub fn candidates(&self, prompt: &str, n: usize) -> Vec<&Skill> {
        let (Some(fts), Some(query)) = (&self.fts, crate::memory::fts_query(prompt)) else {
            return Vec::new();
        };
        let conn = fts.lock().unwrap_or_else(|p| p.into_inner());
        let names: Vec<String> = conn
            .prepare("SELECT name FROM skill_fts WHERE skill_fts MATCH ?1 ORDER BY bm25(skill_fts), name LIMIT ?2")
            .and_then(|mut stmt| {
                stmt.query_map((query, n as i64), |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()
            })
            .unwrap_or_default();
        names.iter().filter_map(|name| self.get(name)).collect()
    }
}

/// Where a live set reloads from, and what to do with each fresh load.
struct Reload {
    home: TeffHome,
    root: PathBuf,
    project_id: String,
    after: Box<dyn Fn(&SkillSet) + Send + Sync>,
}

struct SetInner {
    current: RwLock<Arc<Skills>>,
    reload: Option<Reload>,
    /// Names whose `/<name>` command this set registered.
    commands: Mutex<BTreeSet<String>>,
}

/// The skills of the running engine. A live set loads them again for each new session, so an
/// enable or disable applies there; a fixed set (from [`Skills`]) never changes.
#[derive(Clone)]
pub struct SkillSet(Arc<SetInner>);

impl From<Arc<Skills>> for SkillSet {
    fn from(skills: Arc<Skills>) -> Self {
        SkillSet(Arc::new(SetInner { current: RwLock::new(skills), reload: None, commands: Mutex::default() }))
    }
}

impl SkillSet {
    /// `after` runs on the set after every [`SkillSet::reload`].
    pub fn live(
        skills: Arc<Skills>,
        home: TeffHome,
        root: PathBuf,
        project_id: String,
        after: impl Fn(&SkillSet) + Send + Sync + 'static,
    ) -> Self {
        let reload = Reload { home, root, project_id, after: Box::new(after) };
        SkillSet(Arc::new(SetInner { current: RwLock::new(skills), reload: Some(reload), commands: Mutex::default() }))
    }

    pub fn get(&self) -> Arc<Skills> {
        self.0.current.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Reads the folders and the project's disabled list again. A fixed set, or a library that
    /// cannot be opened, keeps what it has.
    pub fn reload(&self) {
        let Some(r) = &self.0.reload else { return };
        let Ok(library) = Library::open(&r.home) else { return };
        let (fresh, _) = Skills::load_pinned(&r.home, &r.root, &disabled_names(&library, &r.project_id), &library, &r.project_id);
        *self.0.current.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(fresh);
        (r.after)(self);
    }

    /// True when `/<name>` is a command of an enabled skill that this set registered.
    pub fn is_command(&self, name: &str) -> bool {
        self.0.commands.lock().unwrap_or_else(|p| p.into_inner()).contains(name) && self.get().get(name).is_some_and(|s| s.command)
    }

    fn note_command(&self, name: &str) {
        self.0.commands.lock().unwrap_or_else(|p| p.into_inner()).insert(name.to_string());
    }
}

/// `/<name> args` with arguments runs as a prompt: the engine starts a turn with `args` and
/// loads the skill with it.
pub fn runs_as_prompt(shared: &Shared, name: &str, args: &str) -> bool {
    !args.trim().is_empty() && shared.get::<SkillSet>().is_some_and(|set| set.is_command(name))
}

/// Loads `name` into the turn that starts next in `session`.
pub fn arm_for_turn(shared: &Shared, session: &SessionId, name: &str) {
    if let Some(armed) = shared.get::<Armed>() {
        armed.arm(session, name, "");
    }
}

/// The names stored under [`DISABLED_KEY`] for the project; an unreadable value is none.
pub fn disabled_names(library: &Library, project_id: &str) -> Vec<String> {
    let stored = library.setting(project_id, DISABLED_KEY).ok().flatten();
    stored.and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
}

/// Stores `names` (sorted, no repeats) as the project's disabled list.
pub fn store_disabled(library: &Library, project_id: &str, names: &BTreeSet<String>) -> Result<(), String> {
    let json = serde_json::to_string(names).map_err(|e| e.to_string())?;
    library.set_setting(project_id, DISABLED_KEY, &json).map_err(|e| e.to_string())
}

/// The pin's file name in the library, one per skill name.
pub fn skill_pin_key(name: &str) -> String {
    format!("skill:{name}")
}

fn is_trusted(library: &Library, project_id: &str, skill: &Skill) -> bool {
    library.pinned(project_id, &skill_pin_key(&skill.name)).ok().flatten().as_deref() == Some(skill.hash.as_str())
}

/// Pins the skill's current hash for the project, registering the project first.
pub fn trust_skill(library: &Library, project: &ProjectRef, skill: &Skill) -> Result<(), String> {
    library.touch(project).map_err(|e| e.to_string())?;
    library.pin(&project.id, &skill_pin_key(&skill.name), &skill.hash).map_err(|e| e.to_string())
}

fn build_fts<'a>(skills: impl Iterator<Item = &'a Skill>) -> Option<Mutex<Connection>> {
    let conn = Connection::open_in_memory().ok()?;
    conn.execute_batch("CREATE VIRTUAL TABLE skill_fts USING fts5(name, description)").ok()?;
    for s in skills {
        let name = s.name.replace('-', " ");
        conn.execute("INSERT INTO skill_fts (name, description) VALUES (?1, ?2)", (&s.name, format!("{name} {}", s.description)))
            .ok()?;
    }
    Some(Mutex::new(conn))
}

/// The skills under `folder`, one per subfolder holding a `SKILL.md`, in folder-name order.
fn discover(folder: &Path, scope: Scope, warnings: &mut Vec<String>, mut memo: Option<&mut Memo>) -> BTreeMap<String, Skill> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.join("SKILL.md").is_file()).collect())
        .unwrap_or_default();
    dirs.sort();
    let mut found: BTreeMap<String, Skill> = BTreeMap::new();
    for dir in dirs {
        let file = dir.join("SKILL.md");
        let parsed = std::fs::read(&file)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                let text = String::from_utf8(bytes.clone()).map_err(|_| "the file is not UTF-8".to_string())?;
                parse(&dir, &text, &bytes, scope, |raw| match memo.as_deref_mut() {
                    Some(memo) => memo.hash(&dir, raw),
                    None => folder_hash(&dir, raw),
                })
            });
        match parsed {
            Ok(skill) => match found.get(&skill.name) {
                Some(first) => warnings.push(format!(
                    "skill {}: `{}` is already defined by {}; skipped",
                    file.display(),
                    skill.name,
                    first.dir.display()
                )),
                None => {
                    if skill.body.lines().any(|l| l.trim_start().starts_with("!`")) {
                        warnings.push(format!("skill {}: a body line starts with !`; it is kept as text and never run", file.display()));
                    }
                    found.insert(skill.name.clone(), skill);
                }
            },
            Err(why) => warnings.push(format!("skill {}: {why}; skipped", file.display())),
        }
    }
    found
}

/// The frontmatter keys a skill reads; the two aliases are the compatible spellings of `invocation` and `command`.
const FRONT_KEYS: &[&str] = &[
    "name",
    "description",
    "hook",
    "invocation",
    "command",
    "disable-model-invocation",
    "user-invocable",
    "paths",
    "stages",
];

fn parse(dir: &Path, text: &str, raw: &[u8], scope: Scope, hash: impl FnOnce(&[u8]) -> String) -> Result<Skill, String> {
    let (front, body) = frontmatter::split(text, FRONT_KEYS)?;
    let field = |key: &str| -> Result<Option<String>, String> {
        match front.get(key) {
            None => Ok(None),
            Some(v) => v
                .text()
                .map(|t| Some(t.trim().to_string()))
                .ok_or_else(|| format!("`{key}` must be text, not a list")),
        }
    };
    let flag = |key: &str| -> Result<Option<bool>, String> {
        match field(key)?.map(|v| v.to_ascii_lowercase()).as_deref() {
            None => Ok(None),
            Some("true") => Ok(Some(true)),
            Some("false") => Ok(Some(false)),
            Some(other) => Err(format!("`{key}` must be true or false, got `{other}`")),
        }
    };
    let (hide_from_model, user_invocable) = (flag("disable-model-invocation")?, flag("user-invocable")?);
    let name = field("name")?.filter(|n| !n.is_empty()).ok_or("`name` is required")?;
    if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err(format!("`name` must match [a-z0-9-]+, got `{name}`"));
    }
    let description = field("description")?.filter(|d| !d.is_empty()).ok_or("`description` is required")?;
    let hook = field("hook")?.filter(|h| !h.is_empty()).unwrap_or_else(|| first_sentence(&description).to_string());
    let invocation = match field("invocation")?.as_deref() {
        None if hide_from_model == Some(true) => Invocation::User,
        None | Some("auto") => Invocation::Auto,
        Some("user") => Invocation::User,
        Some(other) => return Err(format!("`invocation` must be auto or user, got `{other}`")),
    };
    let command = match field("command")?.as_deref() {
        None if user_invocable == Some(false) => false,
        None | Some("true") => true,
        Some("false") => false,
        Some(other) => return Err(format!("`command` must be true or false, got `{other}`")),
    };
    let list = |key: &str, what: &str| -> Result<Vec<String>, String> {
        match front.get(key) {
            None => Ok(Vec::new()),
            Some(v) => match v.items() {
                Some(items) if (1..=20).contains(&items.len()) => Ok(items.to_vec()),
                _ => Err(format!("`{key}` must be a list of 1 to 20 {what}")),
            },
        }
    };
    let paths = list("paths", "globs")?;
    let stages = list("stages", "stage names")?;
    Ok(Skill {
        name,
        hook: first_words(&hook, HOOK_WORDS),
        description,
        invocation,
        command,
        dir: dir.to_path_buf(),
        body,
        hash: hash(raw),
        scope,
        paths,
        stages,
    })
}

/// Text up to the first sentence end or line break, without the full stop.
fn first_sentence(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|&(i, c)| c == '\n' || (c == '.' && text[i + 1..].chars().next().is_none_or(char::is_whitespace)))
        .map_or(text.len(), |(i, _)| i);
    text[..end].trim()
}

/// The first `n` words of `text`, single-spaced.
pub fn first_words(text: &str, n: usize) -> String {
    text.split_whitespace().take(n).collect::<Vec<_>>().join(" ")
}

/// Run-time artifacts a skill's own scripts write or rebuild from hashed sources; they stay out of the pin.
fn is_artifact(name: &str, dir: bool) -> bool {
    if dir {
        return matches!(name, "__pycache__" | ".git");
    }
    matches!(name, ".DS_Store" | "Thumbs.db") || [".pyc", ".pyo", ".log"].iter().any(|e| name.ends_with(e))
}

static HASH_RUNS: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());

/// How many times the full folder hash ran for the skill directory `dir` in this process (test hook).
#[doc(hidden)]
pub fn folder_hash_runs(dir: &Path) -> usize {
    HASH_RUNS.lock().unwrap_or_else(|p| p.into_inner()).get(dir).copied().unwrap_or(0)
}

// [SOT:skills:hash] SKILL.md alone hashes as its bytes; other files (run-time artifacts left out) add sorted relative paths and contents.
fn folder_hash(dir: &Path, skill_md: &[u8]) -> String {
    HASH_RUNS.lock().unwrap_or_else(|p| p.into_inner()).entry(dir.to_path_buf()).and_modify(|n| *n += 1).or_insert(1);
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.filter_map(Result::ok) {
            let leaf = entry.file_name().to_string_lossy().into_owned();
            let name = format!("{rel}{leaf}");
            match entry.file_type() {
                Ok(t) if is_artifact(&leaf, t.is_dir()) => {}
                Ok(t) if t.is_dir() => walk(&entry.path(), &format!("{name}/"), out),
                Ok(_) if name != "SKILL.md" => out.push((name, entry.path())),
                _ => {}
            }
        }
    }
    let mut others = Vec::new();
    walk(dir, "", &mut others);
    if others.is_empty() {
        return crate::sha::sha256_hex(skill_md);
    }
    others.sort();
    let mut h = Sha256::new();
    h.update(skill_md);
    for (rel, path) in others {
        h.update([0]);
        h.update(rel.as_bytes());
        h.update([0]);
        h.update(std::fs::read(&path).or_else(|_| std::fs::read_link(&path).map(|l| l.to_string_lossy().into_owned().into_bytes())).unwrap_or_default());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// One file of a skill folder as last hashed: path relative to the folder, modification time (ns), size.
type FileStat = (String, u64, u64);

/// What the last hash of one skill folder covered.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Record {
    hash: String,
    files: Vec<FileStat>,
}

/// Stored hashes of the global skills folder; a record whose file stats still match stands in for the hash.
struct Memo {
    key: String,
    old: BTreeMap<String, Record>,
    next: BTreeMap<String, Record>,
}

impl Memo {
    fn read(library: &Library, project_id: &str, folder: &Path) -> Self {
        let key = format!("skillstat:{}", folder.display());
        let old = library.setting(project_id, &key).ok().flatten().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default();
        Memo { key, old, next: BTreeMap::new() }
    }

    /// The folder hash of `dir`: the stored one when no file changed in time or size, else computed.
    fn hash(&mut self, dir: &Path, skill_md: &[u8]) -> String {
        let leaf = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(files) = file_stats(dir) else { return folder_hash(dir, skill_md) };
        let hash = match self.old.get(&leaf) {
            Some(r) if r.files == files => r.hash.clone(),
            _ => folder_hash(dir, skill_md),
        };
        self.next.insert(leaf, Record { hash: hash.clone(), files });
        hash
    }

    /// Writes the records back when they changed; a failed write only costs the next launch a hash.
    fn save(self, library: &Library, project_id: &str) {
        if self.next == self.old {
            return;
        }
        if let Ok(json) = serde_json::to_string(&self.next) {
            let _ = library.set_setting(project_id, &self.key, &json);
        }
    }
}

/// Every file the hash reads plus `SKILL.md`, with modification time and size, sorted; None when a file cannot be read.
fn file_stats(dir: &Path) -> Option<Vec<FileStat>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<FileStat>) -> Option<()> {
        for entry in std::fs::read_dir(dir).ok()?.filter_map(Result::ok) {
            let leaf = entry.file_name().to_string_lossy().into_owned();
            let name = format!("{rel}{leaf}");
            let kind = entry.file_type().ok()?;
            if is_artifact(&leaf, kind.is_dir()) {
                continue;
            }
            if kind.is_dir() {
                walk(&entry.path(), &format!("{name}/"), out)?;
                continue;
            }
            let meta = std::fs::metadata(entry.path()).or_else(|_| std::fs::symlink_metadata(entry.path())).ok()?;
            let nanos = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
            out.push((name, u64::try_from(nanos).unwrap_or(u64::MAX), meta.len()));
        }
        Some(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort();
    Some(out)
}

/// The wiring line: the index, the matcher, the `skill` tool for every agent, the outcome hook,
/// `/skills` and `/<name>`, and the skills, role definitions and role-prompt slot in the slots.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let disabled = disabled_names(&p.library, &p.project.id);
    let (skills, mut warnings) = Skills::load_pinned(&p.home, &p.project.root, &disabled, &p.library, &p.project.id);
    let (roles, role_warnings) = RoleDefs::load(&p.home, &p.project.root);
    warnings.extend(role_warnings);
    let skills = Arc::new(skills);
    let log = Arc::new(InvocationLog::new(b.db().cloned()));
    let armed = Arc::new(Armed::default());
    let registry = b.get::<crate::commands::Registry>();
    let weak = registry.as_ref().map(Arc::downgrade);
    let after = {
        let armed = armed.clone();
        move |set: &SkillSet| {
            if let Some(registry) = weak.as_ref().and_then(std::sync::Weak::upgrade) {
                commands::sync(&registry, set, &armed);
            }
        }
    };
    let set = SkillSet::live(skills, p.home.clone(), p.project.root.clone(), p.project.id.clone(), after);
    let triggers = Arc::new(triggers::SkillTriggers::new());
    let roles = Arc::new(roles.with_skills(set.clone()));
    b.prefix_part(Arc::new(IndexPart::new(set.clone())));
    b.turn_part(Arc::new(
        SkillMatcher::new(set.clone(), b.get::<Asker>(), log.clone(), armed.clone()).with_triggers(triggers.clone()),
    ));
    b.tools(Arc::new(SkillTools::new(set.clone(), log.clone())));
    b.hook(log.clone());
    b.hook(triggers.clone());
    if let Some(registry) = &registry {
        commands::register(registry, &set, &armed, warnings);
    }
    b.put(Arc::new(set));
    b.put(roles.clone());
    b.put(Arc::new(crate::subagents::RolePromptsSlot(roles)));
    b.put(log);
    b.put(armed);
    b.put(triggers);
}
