//! `/permissions` through the engine: list, cap, remove, global copy, accept, registration, write scope.

use crate::commands_common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commands_common::*;
use teff_core::commands::Registry;
use teff_core::engine::EngineBuilder;
use teff_core::learned::{Learnable, LearnedStore, Signature, entry_id};
use teff_core::perm_cmd;
use teff_core::protocol::FrontEnd;
use teff_core::session::{Approvals, SessionHandle, prepare_in};
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_store::project;

const USAGE: &str = "usage: /permissions [list [all]|remove <id>|global <id>|accept]";
const UNPINNED: &str = "the project file changed outside teff; review it, then /permissions accept";

fn sig(exact: &str) -> Signature {
    Signature { exact: exact.to_string(), general: None, class: Learnable::ShellSafe }
}

fn block(sig: &str, count: u32, last: &str) -> String {
    format!(
        "\n[[approval]]\nid = \"{}\"\nsig = \"{sig}\"\nclass = \"shell_safe\"\nstate = \"approved\"\ncount = {count}\nlast = \"{last}\"\n",
        entry_id(sig)
    )
}

struct Rig {
    env: Env,
    root: PathBuf,
    id: String,
    store: Arc<LearnedStore>,
    live: Arc<Mutex<Option<Arc<LearnedStore>>>>,
}

impl Rig {
    fn new() -> Self {
        let env = Env::new();
        let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
        let store = Arc::new(LearnedStore::open(&prepared.project.root, &env.teff_home(), &prepared.project.id));
        Rig { root: prepared.project.root.clone(), id: prepared.project.id.clone(), env, store, live: Arc::default() }
    }

    fn file(&self) -> PathBuf {
        self.root.join(".teff").join("permissions.toml")
    }

    fn global_file(&self) -> PathBuf {
        self.env.home().join("permissions.toml")
    }

    /// Writes the project file by hand and accepts it, so it is pinned.
    fn seed(&self, blocks: &[String]) {
        std::fs::create_dir_all(self.root.join(".teff")).unwrap();
        std::fs::write(self.file(), format!("version = 1\n{}", blocks.concat())).unwrap();
        self.store.accept_changed().unwrap();
    }

    fn append(&self, text: &str) {
        let mut s = std::fs::read_to_string(self.file()).unwrap();
        s.push_str(text);
        std::fs::write(self.file(), s).unwrap();
    }

    fn other_project(&self) -> project::ProjectRef {
        let dir = self.env.tmp.path().join("other");
        std::fs::create_dir_all(&dir).unwrap();
        let p = project::discover(&dir).unwrap();
        self.env.library().touch(&p).unwrap();
        p
    }

    /// Opens a session whose wiring registers `/permissions` over its own store.
    async fn open(&self) -> (FrontEnd, SessionHandle) {
        let slot = self.live.clone();
        let (mut front, handle) =
            engine_with(&self.env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
                *slot.lock().unwrap() = b.get::<LearnedStore>();
            });
        start(&mut front).await;
        (front, handle)
    }

    /// The store the opened session built.
    fn live(&self) -> Arc<LearnedStore> {
        self.live.lock().unwrap().clone().expect("a session was opened")
    }
}

async fn run(front: &mut FrontEnd, args: &str) -> Vec<teff_core::protocol::Event> {
    command(front, "permissions", args).await
}

async fn say(front: &mut FrontEnd, args: &str) -> Vec<String> {
    said_lines(&run(front, args).await)
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.components().any(|c| c.as_os_str() == "library") || path.ends_with(Path::new(".teff").join("state")) {
                continue;
            }
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

fn changed(before: &BTreeMap<PathBuf, Vec<u8>>, after: &BTreeMap<PathBuf, Vec<u8>>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = before.keys().chain(after.keys()).cloned().collect();
    paths.sort();
    paths.dedup();
    paths.retain(|p| before.get(p) != after.get(p));
    paths
}

// the rules section opens /permissions (32/01); these tests check the learned approvals after it
fn learned(events: &[teff_core::protocol::Event]) -> Vec<(String, Vec<String>)> {
    let groups = grouped(events);
    assert!(groups.first().is_some_and(|g| g.0.starts_with("rules")), "rules section first: {groups:?}");
    groups.into_iter().skip(1).collect()
}

#[tokio::test]
async fn list_orders_scopes_then_newest_and_shows_old_rules_and_warnings() {
    let rig = Rig::new();
    rig.seed(&[block("shell: cargo build", 3, "2026-10-01"), block("shell: cargo check", 3, "2026-10-20")]);
    std::fs::write(rig.global_file(), format!("version = 1\n{}", block("shell: cargo fmt", 5, "2026-10-10"))).unwrap();
    let lib = rig.env.library();
    lib.add_rule(&rig.id, "a-rule").unwrap();
    lib.add_rule(&rig.id, "b-rule").unwrap();
    let (mut front, handle) = rig.open().await;

    let line = |scope: &str, count: u32, last: &str, sig: &str| {
        format!("{}  {scope}  approved  x{count}  {last}  {sig}", entry_id(sig))
    };
    let expected = vec![
        (
            "learned approvals".to_string(),
            vec![
                line("project", 3, "2026-10-20", "shell: cargo check"),
                line("project", 3, "2026-10-01", "shell: cargo build"),
                line("global", 5, "2026-10-10", "shell: cargo fmt"),
            ],
        ),
        ("old rules".to_string(), vec!["legacy:1  a-rule".to_string(), "legacy:2  b-rule".to_string()]),
    ];
    assert_eq!(learned(&run(&mut front, "").await), expected);
    assert_eq!(learned(&run(&mut front, "list").await), expected);

    rig.append("\n# edited by hand\n");
    let groups = learned(&run(&mut front, "list").await);
    assert_eq!(groups[0].1.len(), 3, "unhonoured entries are still listed");
    let last = groups.last().unwrap().1.last().unwrap();
    assert!(last.contains("changed outside teff") && last.contains("/permissions accept"), "{last}");
    finish(front, handle).await;

    let empty = Rig::new();
    let (mut front, handle) = empty.open().await;
    assert_eq!(
        learned(&run(&mut front, "list").await),
        [("learned approvals".to_string(), vec!["no learned approvals".to_string()])]
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn list_caps_at_forty_entries_and_list_all_prints_every_one() {
    let rig = Rig::new();
    let blocks: Vec<String> = (0..45).map(|i| block(&format!("shell: cmd{i:02}"), 3, "2026-10-01")).collect();
    rig.seed(&blocks);
    let (mut front, handle) = rig.open().await;

    let groups = learned(&run(&mut front, "list").await);
    assert_eq!(groups[0].1.len(), 41);
    assert_eq!(groups[0].1[40], "and 5 more (use /permissions list all)");
    let all = learned(&run(&mut front, "list all").await);
    assert_eq!(all[0].1.len(), 45);
    assert!(all[0].1.iter().all(|l| !l.starts_with("and ")));
    finish(front, handle).await;
}

#[tokio::test]
async fn remove_deletes_a_learned_entry_a_legacy_rule_and_refuses_when_unpinned() {
    let rig = Rig::new();
    rig.seed(&[block("shell: cargo build", 3, "2026-10-01"), block("shell: cargo check", 3, "2026-10-20")]);
    let other = rig.other_project();
    let lib = rig.env.library();
    for rule in ["a-rule", "b-rule", "c-rule"] {
        lib.add_rule(&rig.id, rule).unwrap();
    }
    lib.add_rule(&other.id, "b-rule").unwrap();
    let (mut front, handle) = rig.open().await;

    let build = entry_id("shell: cargo build");
    assert_eq!(say(&mut front, &format!("remove {build}")).await, [format!("removed {build}")]);
    let reopened = LearnedStore::open(&rig.root, &rig.env.teff_home(), &rig.id);
    assert!(reopened.warnings().is_empty(), "the pin still matches: {:?}", reopened.warnings());
    assert_eq!(reopened.entries().len(), 1);

    assert_eq!(say(&mut front, "remove 00000000").await, ["no entry 00000000"]);
    for bad in ["remove", "remove XYZ", "remove ABCDEF01", "remove 1234567", "remove legacy:0", "remove legacy:x", "remove a b"] {
        assert_eq!(say(&mut front, bad).await, [USAGE], "{bad}");
    }

    assert_eq!(say(&mut front, "remove legacy:2").await, ["removed legacy:2"]);
    assert_eq!(lib.rules(&rig.id).unwrap(), ["a-rule", "c-rule"]);
    assert_eq!(lib.rules(&other.id).unwrap(), ["b-rule"]);
    assert_eq!(say(&mut front, "remove legacy:3").await, ["no entry legacy:3"]);

    rig.append("\n# edited by hand\n");
    let before = std::fs::read_to_string(rig.file()).unwrap();
    let check = entry_id("shell: cargo check");
    assert_eq!(say(&mut front, &format!("remove {check}")).await, [UNPINNED]);
    assert_eq!(std::fs::read_to_string(rig.file()).unwrap(), before, "nothing changed");
    finish(front, handle).await;
}

#[tokio::test]
async fn global_copy_is_seen_by_a_second_project_and_accept_honours_a_hand_edit() {
    let rig = Rig::new();
    rig.seed(&[block("shell: cargo build", 3, "2026-10-01"), block("shell: cargo check", 4, "2026-10-20")]);
    let (mut front, handle) = rig.open().await;

    let build = entry_id("shell: cargo build");
    assert_eq!(say(&mut front, &format!("global {build}")).await, [format!("copied {build} to the global file")]);
    assert_eq!(say(&mut front, "global deadbeef").await, ["no project entry deadbeef"]);
    assert_eq!(say(&mut front, "global nothex").await, [USAGE]);
    let other = rig.other_project();
    let second = LearnedStore::open(&other.root, &rig.env.teff_home(), &other.id);
    assert!(second.lookup(&sig("shell: cargo build")).is_some());
    assert!(second.lookup(&sig("shell: cargo check")).is_none());
    let entry = second.entries().into_iter().find(|e| e.id == build).unwrap();
    assert_eq!((entry.count, entry.state.as_str()), (3, "approved"));

    rig.append(&block("shell: cargo test", 3, "2026-10-25"));
    let groups = learned(&run(&mut front, "list").await);
    assert!(groups[0].1.last().unwrap().contains("changed outside teff"), "{groups:?}");
    assert!(rig.live().lookup(&sig("shell: cargo test")).is_none());

    let lines = say(&mut front, "accept").await;
    assert_eq!(lines[0], "honouring 3 entries in .teff/permissions.toml");
    assert!(lines.last().unwrap().contains("reading"), "{lines:?}");
    assert!(rig.live().lookup(&sig("shell: cargo test")).is_some());
    let groups = learned(&run(&mut front, "list").await);
    assert!(groups.iter().flat_map(|g| &g.1).all(|l| !l.contains("changed outside teff")));
    finish(front, handle).await;
}

#[tokio::test]
async fn without_a_learned_store_the_command_is_not_registered() {
    let rig = Rig::new();
    let prepared = prepare_in(rig.env.teff_home(), &rig.env.root).unwrap();
    let mut b = EngineBuilder::new();
    b.put(Arc::new(Registry::new()));
    perm_cmd::install(&mut b, &prepared);
    assert!(b.get::<Registry>().unwrap().find("permissions").is_none());
}

#[tokio::test]
async fn every_subcommand_writes_only_the_permissions_files() {
    let rig = Rig::new();
    rig.seed(&[block("shell: cargo build", 3, "2026-10-01"), block("shell: cargo check", 3, "2026-10-20")]);
    rig.env.library().add_rule(&rig.id, "a-rule").unwrap();
    let (mut front, handle) = rig.open().await;
    let tree = rig.env.tmp.path().to_path_buf();
    let build = entry_id("shell: cargo build");

    let read_only = ["", "list", "list all", "remove 00000000", "remove nonsense", "global deadbeef", "global nothex"];
    for args in read_only {
        let before = snapshot(&tree);
        run(&mut front, args).await;
        assert_eq!(changed(&before, &snapshot(&tree)), Vec::<PathBuf>::new(), "/permissions {args}");
    }

    let writing = [format!("global {build}"), format!("remove {build}"), "remove legacy:1".to_string(), "accept".to_string()];
    for args in writing {
        let before = snapshot(&tree);
        run(&mut front, &args).await;
        for p in changed(&before, &snapshot(&tree)) {
            assert_eq!(p.file_name().unwrap(), "permissions.toml", "/permissions {args} wrote {}", p.display());
        }
    }
    finish(front, handle).await;
}

#[test]
fn remove_rule_reports_whether_a_row_was_deleted() {
    let env = Env::new();
    let proj = env.project();
    let lib = env.library();
    lib.touch(&proj).unwrap();
    lib.add_rule(&proj.id, "a-rule").unwrap();
    assert!(!lib.remove_rule(&proj.id, "missing").unwrap());
    assert!(lib.remove_rule(&proj.id, "a-rule").unwrap());
    assert!(!lib.remove_rule(&proj.id, "a-rule").unwrap());
}
