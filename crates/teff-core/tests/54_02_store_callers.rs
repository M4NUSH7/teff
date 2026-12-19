//! Every command and the session open the store in the project's state folder.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::fs::FileTimes;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use rusqlite::Connection;
use serde_json::{Value, json};
use teff_core::engine::DirectPipeline;
use teff_core::index::{CodeIndex, IndexOptions, is_excluded, open_code};
use teff_core::memory::archive::Archiver;
use teff_core::memory::dig::Ladder;
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{
    Approvals, BuilderFn, Prepared, SessionHandle, SessionOptions, export_store, open, prepare_with, remove_project,
    synced_warning,
};
use teff_core::stats::{Scope, sources};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_core::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};
use teff_store::project::{canonical, discover};
use teff_store::{Db, Library, ProjectRef, StoreKind, StorePaths, TeffHome, blobs};
use tempfile::TempDir;
use tools_common::{Env, session_agent};

/// Set for the child run that reads the store through `dig`.
const DIG_ROOT: &str = "TEFF_54_02_DIG_ROOT";

struct Fx {
    _tmp: TempDir,
    base: PathBuf,
    root: PathBuf,
    home: TeffHome,
    paths: StorePaths,
}

fn state_of(root: &Path) -> PathBuf {
    root.join(".teff").join("state")
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path()).unwrap();
    let root = base.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let home = TeffHome::at_with_user_home(base.join("teff-home"), base.join("user-home"));
    home.ensure().unwrap();
    std::fs::write(home.config_toml(), "[judge]\nmode = 'off'\n[plan]\nenforce = false\n").unwrap();
    let paths = StorePaths::at(state_of(&root));
    Fx { _tmp: tmp, base, root, home, paths }
}

impl Fx {
    fn prepared(&self) -> Prepared {
        prepare_with(self.home.clone(), &self.root, self.paths.clone()).unwrap()
    }

    fn library(&self) -> Library {
        Library::open(&self.home).unwrap()
    }

    /// A project of the registry with a memory store in its state folder.
    fn register(&self, name: &str, id: &str) -> ProjectRef {
        let root = self.base.join(name);
        let state = state_of(&root);
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("project-id"), format!("{id}\n")).unwrap();
        Db::open_as(&state.join("memory.teffdb"), StoreKind::Memory).map(drop).unwrap();
        let project = discover(&root).unwrap();
        self.library().touch(&project).unwrap();
        project
    }
}

fn scripted(prepared: Prepared, replies: ScriptedProvider, tools: Option<Arc<dyn ToolProvider>>) -> (FrontEnd, SessionHandle) {
    let builder: BuilderFn = Box::new(move |b| {
        b.models(Arc::new(StaticModels::new(Arc::new(replies))));
        b.pipeline(Arc::new(DirectPipeline));
        if let Some(tools) = tools {
            b.tools(tools);
        }
    });
    let options = SessionOptions { approvals: Approvals::DenyAll, builder: Some(builder), ..Default::default() };
    open(prepared, options).unwrap()
}

/// Events up to and including the first one `stop` accepts.
async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(60), front.events.recv())
            .await
            .unwrap_or_else(|_| panic!("no wanted event; saw {out:?}"))
            .expect("the event channel closed");
        let done = stop(&event);
        out.push(event);
        if done {
            return out;
        }
    }
}

async fn turn(front: &mut FrontEnd, text: &str) {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: text.into() }).await.unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await;
}

async fn close(mut front: FrontEnd, handle: SessionHandle) {
    front.ops.send(Op::Shutdown).await.unwrap();
    until(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
}

/// Stores its `text` input as a blob and remembers the hash.
struct Keep {
    def: ToolDef,
    stored: Arc<Mutex<Option<String>>>,
}

impl Tool for Keep {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, _input: &Value) -> String {
        "keep".into()
    }

    fn actions(&self, _input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        Ok(vec![Action::new(ActionKind::Read, "keep")])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let text = input.get("text").and_then(Value::as_str).unwrap_or("");
            match cx.put_blob(text.as_bytes()) {
                Ok(sha) => {
                    *self.stored.lock().unwrap() = Some(sha.clone());
                    ToolOutput::ok(sha)
                }
                Err(e) => ToolOutput::failed(e.to_string()),
            }
        })
    }
}

struct Keeper(Arc<Mutex<Option<String>>>);

impl ToolProvider for Keeper {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let def = ToolDef {
            name: "keep".into(),
            description: "Stores text.".into(),
            schema: json!({"type": "object", "properties": {"text": {"type": "string"}}}),
            read_only: true,
        };
        vec![Arc::new(Keep { def, stored: self.0.clone() })]
    }
}

fn markdown_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect()
}

#[tokio::test]
async fn handoffs_and_blobs_are_in_state() {
    let f = fx();
    let stored = Arc::new(Mutex::new(None));
    let replies = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "keep", json!({"text": "a large tool result"}))]),
        text_reply("done"),
        text_reply("Run the tests next."),
        text_reply("Run the tests next."),
    ]);
    let (mut front, handle) = scripted(f.prepared(), replies, Some(Arc::new(Keeper(stored.clone()))));
    turn(&mut front, "keep this").await;
    front.ops.send(Op::SlashCommand { name: "handoff".into(), args: String::new() }).await.unwrap();
    until(&mut front, |e| match e {
        Event::Text { text, .. } => {
            let lower = text.to_ascii_lowercase();
            lower.contains("handoff") || lower.contains("notes for the next session")
        }
        Event::Error { .. } => true,
        _ => false,
    })
    .await;
    close(front, handle).await;

    let state = state_of(&f.root);
    let sha = stored.lock().unwrap().clone().expect("the tool stored a blob");
    let blob = blobs::blob_path(&state, &sha);
    assert!(blob.is_file(), "no blob at {}", blob.display());
    assert_eq!(markdown_in(&state.join("handoffs")).len(), 1, "one handoff file in the state folder");
    for project in std::fs::read_dir(f.home.library()).unwrap().flatten() {
        assert!(markdown_in(&project.path().join("handoffs")).is_empty(), "a handoff under library/");
    }
}

#[test]
fn hand_built_paths_use_the_registry() {
    if let Some(root) = std::env::var_os(DIG_ROOT) {
        let state = canonical(&state_of(Path::new(&root))).unwrap();
        let ladder = Ladder::new(PathBuf::from(&root));
        assert_eq!(canonical(&ladder.library).ok(), Some(state.clone()), "dig reads {:?}", ladder.library);
        assert_eq!(ladder.archive.and_then(|a| canonical(&a).ok()), Some(state.join("archive")));
        return;
    }
    let f = fx();
    let here = f.register("here", "0123456789ab");
    let there = f.register("there", "ba9876543210");

    let mut found: Vec<(String, PathBuf)> = sources(&f.home, &here, &Scope::All)
        .unwrap()
        .into_iter()
        .map(|s| (s.project, canonical(s.db.path()).unwrap()))
        .collect();
    found.sort();
    let want = |p: &ProjectRef| (p.name.clone(), canonical(&state_of(&p.root).join("memory.teffdb")).unwrap());
    assert_eq!(found, [want(&here), want(&there)], "stats");
    let one = sources(&f.home, &here, &Scope::Project).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(canonical(one[0].db.path()).unwrap(), want(&here).1);

    std::fs::create_dir_all(state_of(&here.root).join("archive")).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["hand_built_paths_use_the_registry", "--exact", "--nocapture"])
        .env(DIG_ROOT, &here.root)
        .env("TEFF_HOME", f.home.root())
        .env("HOME", f.base.join("user-home"))
        .env("USERPROFILE", f.base.join("user-home"))
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.contains("1 passed"), "dig: {said}");

    let trace = command_source("cmd/trace.rs");
    assert!(!trace.contains("teff.db") && !trace.contains("folder_name"), "trace still reads the library folder");
    assert!(
        trace.contains("StorePaths") || trace.contains(".teff/state") || trace.contains("\"state\""),
        "trace does not open the state folder"
    );
}

/// The text of a source file of the binary crate.
fn command_source(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff/src").join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn a_missing_project_is_skipped() {
    let f = fx();
    let here = f.register("here", "0123456789ab");
    let gone = f.register("gone", "ba9876543210");
    std::fs::remove_dir_all(&gone.root).unwrap();

    let names: Vec<String> = sources(&f.home, &here, &Scope::All)
        .expect("a missing project is never an error")
        .into_iter()
        .map(|s| s.project)
        .collect();
    assert_eq!(names, ["here"]);
    assert!(!gone.root.exists(), "nothing is made at the missing path");

    let lib = f.library();
    remove_project(&lib, &gone.id, false).expect("a missing project can be removed");
    assert!(lib.get(&gone.id).unwrap().is_none());

    assert!(command_source("cmd/projects.rs").contains("missing"), "`projects list` marks a missing path");
}

#[tokio::test]
async fn no_store_note() {
    let note = "No project store here";
    for reason in [Some("home folder"), None] {
        let f = fx();
        let mut prepared = f.prepared();
        prepared.no_store = reason.map(str::to_string);
        let (mut front, handle) = scripted(prepared, ScriptedProvider::new(Vec::new()), None);
        let mut events = until(&mut front, |e| matches!(e, Event::SessionStarted { .. })).await;
        while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(700), front.events.recv()).await {
            events.push(event);
        }
        close(front, handle).await;

        let notes: Vec<String> = events.iter().map(|e| format!("{e:?}")).filter(|e| e.contains(note)).collect();
        match reason {
            Some(why) => {
                assert_eq!(notes.len(), 1, "one note: {events:?}");
                assert!(notes[0].contains(why), "{notes:?}");
                assert!(notes[0].contains("open teff in a project folder to keep memory with it"), "{notes:?}");
                assert!(f.paths.memory_db().is_file(), "the session runs on the fallback store");
            }
            None => assert!(notes.is_empty(), "{notes:?}"),
        }
    }
}

/// What the `search` tool answers for `input`.
async fn search(env: &Env, input: Value) -> String {
    let tools = env.provider(env.no_rtk(), &[]).tools(&session_agent());
    let tool = tools.iter().find(|t| t.def().name == "search").expect("a search tool");
    tool.call(input, &env.cx("c1")).await.content
}

#[tokio::test]
async fn state_is_never_indexed() {
    for ignore_line in [true, false] {
        let env = Env::new();
        let state = state_of(&env.root);
        env.write(".teff/tools/helper.rs", "pub fn kept_helper_symbol() {}\n");
        env.write(".teff/state/handoffs/leak.rs", "pub fn leaked_state_symbol() {} // STATE_ONLY_TEXT\n");
        if ignore_line {
            env.write(".teff/.gitignore", "state/\n");
        }

        // The index, with `.teff/` taken back out of the default excludes.
        let opts = IndexOptions { exclude: vec!["!.teff/".into()], languages: Vec::new() };
        let store = open_code(&StorePaths::at(env.tmp.path().join("idx"))).unwrap();
        let index = CodeIndex::open_with(store.db.clone(), env.root.clone(), opts.clone()).unwrap();
        index.ensure().unwrap();
        assert!(!index.find("kept_helper_symbol", 5).unwrap().is_empty(), "the re-include works");
        assert!(index.find("leaked_state_symbol", 5).unwrap().is_empty(), "state indexed (ignore line: {ignore_line})");
        assert!(is_excluded(&env.root, ".teff/state/handoffs/leak.rs", &opts), "ignore line: {ignore_line}");
        assert!(!index.included(".teff/state/handoffs/leak.rs"), "ignore line: {ignore_line}");

        let control = search(&env, json!({"pattern": "kept_helper_symbol", "path": ".teff/tools/helper.rs"})).await;
        assert!(control.contains("kept_helper_symbol"), "{control}");
        for input in [
            json!({"pattern": "STATE_ONLY_TEXT"}),
            json!({"pattern": "STATE_ONLY_TEXT", "path": ".teff/state"}),
            json!({"pattern": "STATE_ONLY_TEXT", "path": ".teff/state/handoffs/leak.rs"}),
        ] {
            let said = search(&env, input.clone()).await;
            assert!(!said.contains("leaked_state_symbol"), "search {input} (ignore line: {ignore_line}): {said}");
        }

        // The archive walk, with a root that covers the whole `.teff` folder.
        let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
        for rel in [".teff/notes.md", ".teff/state/project-id", ".teff/state/stray.md", ".teff/state/blobs/ab/blob"] {
            let path = env.write(rel, "old\n");
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_times(FileTimes::new().set_modified(old)).unwrap();
        }
        let mut settings = tools_common::settings(teff_core::config::Workflow::default());
        settings.config.memory.archive.roots = vec![".teff".into()];
        settings.config.memory.archive.tracked = true;
        settings.config.memory.archive.after_days = 30;
        let report = Archiver::new(env.db.clone(), env.root.clone(), state.clone(), Arc::new(settings))
            .run(true, true)
            .unwrap();
        assert!(report.files.iter().any(|p| p.ends_with("notes.md")), "{:?}", report.lines);
        let leaked: Vec<&PathBuf> = report.files.iter().filter(|p| p.starts_with(&state)).collect();
        assert!(leaked.is_empty(), "the archive walks the state folder: {leaked:?}");
    }
}

#[test]
fn doctor_warns_in_a_synced_folder() {
    let warning = "the store is in a synced folder: a sync during a write can damage it";
    let state = |parent: &str| {
        let mut path = PathBuf::from("/home/u");
        path.extend(parent.split('/'));
        state_of(&path.join("proj"))
    };
    for synced in ["OneDrive", "Dropbox", "Google Drive", "iCloudDrive", "Library/Mobile Documents"] {
        assert_eq!(synced_warning(&state(synced)), Some(warning), "{synced}");
    }
    for plain in ["work", "Mobile Documents", "Library/Caches", "OneDriveBackup", "drive/dropbox-notes"] {
        assert_eq!(synced_warning(&state(plain)), None, "{plain}");
    }

    let doctor = command_source("cmd/doctor.rs");
    assert!(doctor.contains("synced_warning"), "doctor shows no synced-folder warning");
    assert!(
        doctor.contains("code_db") || doctor.contains("CODE_DB") || doctor.contains("code.teffdb"),
        "doctor does not show the code file"
    );
}

#[test]
fn projects_has_no_relink() {
    for rel in ["cmd/projects.rs", "main.rs"] {
        assert!(!command_source(rel).to_ascii_lowercase().contains("relink"), "{rel} still names relink");
    }
    let projects = command_source("cmd/projects.rs");
    assert!(projects.contains("data: bool"), "`rm` has no --data flag");
    assert!(projects.contains("remove_project"), "`rm` does not use the shared removal");

    let f = fx();
    let project = f.register("here", "0123456789ab");
    let state = state_of(&project.root);
    std::fs::write(project.root.join(".teff").join("sot.toml"), "").unwrap();
    let lib = f.library();
    lib.pin(&project.id, ".teff/hooks/pre.sh", "aaaa").unwrap();

    remove_project(&lib, &project.id, false).unwrap();
    assert!(lib.get(&project.id).unwrap().is_none());
    assert_eq!(lib.pinned(&project.id, ".teff/hooks/pre.sh").unwrap(), None);
    assert!(state.join("memory.teffdb").is_file(), "`rm` without --data keeps state/");

    lib.touch(&project).unwrap();
    remove_project(&lib, &project.id, true).unwrap();
    assert!(lib.get(&project.id).unwrap().is_none());
    assert!(!state.exists(), "`rm --data` removes state/");
    assert!(project.root.join(".teff").join("sot.toml").is_file(), "only state/ goes");
}

fn session_ids(db: &Path) -> Vec<String> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT id FROM sessions ORDER BY id").unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

fn messages(db: &Path) -> i64 {
    Connection::open(db).unwrap().query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn export_copies_the_store() {
    let f = fx();
    let (mut front, handle) = scripted(f.prepared(), ScriptedProvider::new(vec![text_reply("done")]), None);
    turn(&mut front, "remember this session").await;
    close(front, handle).await;
    std::fs::create_dir_all(f.paths.handoffs()).unwrap();
    std::fs::write(f.paths.handoffs().join("h.md"), "kept").unwrap();

    let out = f.base.join("out");
    export_store(&f.paths, &out).unwrap();
    export_store(&f.paths, &out).expect("an older export is replaced");

    let copy = out.join("memory.teffdb");
    assert!(copy.is_file());
    assert_eq!(session_ids(&copy), session_ids(&f.paths.memory_db()));
    assert_eq!(session_ids(&copy).len(), 1);
    assert!(messages(&copy) > 0);
    assert_eq!(messages(&copy), messages(&f.paths.memory_db()));
    assert_eq!(std::fs::read_to_string(out.join("handoffs").join("h.md")).unwrap(), "kept");
    assert!(!out.join("memory.teffdb.bak").exists(), "an exported copy is never migrated");

    let projects = command_source("cmd/projects.rs");
    assert!(projects.contains("export_store"), "`export` does not use the shared copy");
    assert!(!projects.contains("upgrade_copy"), "an exported copy is still upgraded");
}
