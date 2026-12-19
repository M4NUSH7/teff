//! A project's store lies in its own state folder and the registry follows it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use sha2::{Digest, Sha256};
use teff_store::project::{canonical, project_name};
use teff_store::{Db, Library, Located, Location, ProjectRef, StoreKind, StorePaths, TeffHome, locate};
use tempfile::TempDir;

const MAX_FILES: usize = 20_000;
/// Set for the child run of `an_old_library_folder_is_left_alone`.
const OLD_BASE: &str = "TEFF_54_01_OLD_BASE";

struct Fx {
    _tmp: TempDir,
    base: PathBuf,
    home: TeffHome,
}

fn home_of(base: &Path) -> TeffHome {
    TeffHome::at_with_user_home(base.join("teff-home"), base.join("user-home"))
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path()).unwrap();
    std::fs::create_dir_all(base.join("user-home")).unwrap();
    let home = home_of(&base);
    home.ensure().unwrap();
    Fx { _tmp: tmp, base, home }
}

impl Fx {
    fn folder(&self, rel: &str) -> PathBuf {
        let dir = self.base.join("work").join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn library(&self) -> Library {
        Library::open(&self.home).unwrap()
    }
}

fn located(home: &TeffHome, dir: &Path) -> Located {
    match locate(dir, home, MAX_FILES).unwrap() {
        Location::Store(found) => found,
        Location::NoStore { reason, .. } => panic!("no store for {}: {reason}", dir.display()),
    }
}

/// What every start does: locate, the first write, the registry row.
fn start(home: &TeffHome, root: &Path) -> Located {
    let found = located(home, root);
    Db::open_as(&found.paths.memory_db(), StoreKind::Memory).map(drop).unwrap();
    let project = ProjectRef {
        id: found.id.clone(),
        name: project_name(root),
        root: root.to_path_buf(),
        is_git: root.join(".git").exists(),
    };
    Library::open(home).unwrap().touch(&project).unwrap();
    found
}

fn same(a: &Path, b: &Path) -> bool {
    matches!((canonical(a), canonical(b)), (Ok(a), Ok(b)) if a == b)
}

fn state_of(root: &Path) -> PathBuf {
    root.join(".teff").join("state")
}

fn is_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn id_file(root: &Path) -> String {
    std::fs::read_to_string(state_of(root).join("project-id")).unwrap().trim().to_string()
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(next) = open.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                out.insert(path, bytes);
            }
        }
    }
    out
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let dest = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_dir(&path, &dest);
        } else {
            std::fs::copy(&path, &dest).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// Pins, mode and one rule, so a move can keep them and a copy can be shown to have none.
fn grant(lib: &Library, id: &str) {
    lib.pin(id, ".teff/hooks/pre.sh", "aaaa").unwrap();
    lib.set_mode(id, "yolo", true).unwrap();
    lib.add_rule(id, "shell(ls)").unwrap();
}

fn assert_granted(lib: &Library, id: &str) {
    assert_eq!(lib.pinned(id, ".teff/hooks/pre.sh").unwrap().as_deref(), Some("aaaa"), "the trust pin");
    assert_eq!(lib.mode(id).unwrap().map(|m| m.0).as_deref(), Some("yolo"), "the mode");
    assert_eq!(lib.rules(id).unwrap(), ["shell(ls)"], "the rules");
}

#[test]
fn store_is_in_the_project() {
    let f = fx();
    let root = f.folder("alpha");
    let first = start(&f.home, &root);

    assert!(same(first.paths.state(), &state_of(&root)), "{:?}", first.paths);
    assert!(!first.linked_worktree);
    assert!(is_id(&first.id), "{}", first.id);
    let text = std::fs::read_to_string(state_of(&root).join("project-id")).unwrap();
    assert_eq!(text.lines().count(), 1, "{text:?}");
    assert_eq!(text.trim(), first.id);
    assert!(state_of(&root).join("memory.teffdb").is_file());
    let library = names_in(&f.home.library());
    assert!(library.iter().all(|n| n.starts_with("index.db")), "nothing of the project under library/: {library:?}");

    assert_eq!(start(&f.home, &root).id, first.id);
    assert_eq!(id_file(&root), first.id);
    // The id comes from the file, never from the path.
    std::fs::write(state_of(&root).join("project-id"), "0123456789ab\n").unwrap();
    assert_eq!(located(&f.home, &root).id, "0123456789ab");

    let other = f.folder("beta");
    assert_ne!(start(&f.home, &other).id, first.id);
}

#[test]
fn a_moved_folder_keeps_its_store() {
    let f = fx();
    let old = f.folder("old/proj");
    let first = start(&f.home, &old);
    grant(&f.library(), &first.id);
    std::fs::create_dir_all(first.paths.handoffs()).unwrap();
    std::fs::write(first.paths.handoffs().join("h.md"), "kept").unwrap();

    let new = f.folder("new").join("moved");
    std::fs::rename(&old, &new).unwrap();
    let second = start(&f.home, &new);

    assert_eq!(second.id, first.id);
    assert!(same(second.paths.state(), &state_of(&new)), "{:?}", second.paths);
    assert!(!old.exists(), "nothing is made at the old path");
    assert!(second.paths.memory_db().is_file());
    assert_eq!(std::fs::read_to_string(second.paths.handoffs().join("h.md")).unwrap(), "kept");
    let lib = f.library();
    let rows = lib.list().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(same(&rows[0].path, &new), "{rows:?}");
    assert_granted(&lib, &first.id);
}

#[test]
fn a_copied_folder_gets_a_new_id() {
    let f = fx();
    let original = f.folder("proj");
    let first = start(&f.home, &original);
    grant(&f.library(), &first.id);
    std::fs::create_dir_all(first.paths.handoffs()).unwrap();
    std::fs::write(first.paths.handoffs().join("h.md"), "kept").unwrap();

    let copy = f.base.join("work").join("proj-copy");
    copy_dir(&original, &copy);
    let second = start(&f.home, &copy);

    assert_ne!(second.id, first.id);
    assert!(is_id(&second.id), "{}", second.id);
    assert!(same(second.paths.state(), &state_of(&copy)), "{:?}", second.paths);
    assert_eq!(id_file(&copy), second.id);
    assert_eq!(id_file(&original), first.id);
    assert_eq!(std::fs::read_to_string(second.paths.handoffs().join("h.md")).unwrap(), "kept");
    assert!(second.paths.memory_db().is_file());

    let lib = f.library();
    assert_eq!(lib.pinned(&second.id, ".teff/hooks/pre.sh").unwrap(), None, "a copy inherits no pin");
    assert_eq!(lib.mode(&second.id).unwrap(), None, "a copy inherits no mode");
    assert!(lib.rules(&second.id).unwrap().is_empty(), "a copy inherits no rule");
    assert_granted(&lib, &first.id);
    assert!(same(&lib.get(&first.id).unwrap().unwrap().path, &original));
    assert!(same(&lib.get(&second.id).unwrap().unwrap().path, &copy));

    assert_eq!(start(&f.home, &original).id, first.id, "the original keeps its id");
    assert_eq!(start(&f.home, &copy).id, second.id, "the copy is stable");
}

#[test]
fn a_linked_worktree_uses_the_main_checkout() {
    let f = fx();
    let main = f.folder("main");
    git(&main, &["init", "--quiet"]);
    git(&main, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
    git(&main, &["worktree", "add", "--quiet", "-b", "side", "../side"]);
    let side = f.base.join("work").join("side");

    let from_side = located(&f.home, &side);
    assert!(from_side.linked_worktree);
    assert!(same(from_side.paths.state(), &state_of(&main)), "{:?}", from_side.paths);
    assert!(!state_of(&side).exists(), "a linked worktree has no state folder of its own");
    let deeper = side.join("src");
    std::fs::create_dir_all(&deeper).unwrap();
    assert_eq!(located(&f.home, &deeper), from_side);

    let from_main = located(&f.home, &main);
    assert!(!from_main.linked_worktree);
    assert_eq!(from_main.id, from_side.id);
    assert!(same(from_main.paths.state(), from_side.paths.state()));

    // A `.git` file whose target is missing: the folder itself is the main checkout.
    let broken = f.folder("broken");
    std::fs::write(broken.join(".git"), format!("gitdir: {}\n", f.base.join("gone").display())).unwrap();
    let alone = located(&f.home, &broken);
    assert!(same(alone.paths.state(), &state_of(&broken)), "{:?}", alone.paths);
}

#[test]
fn gitignore_is_written_once() {
    let f = fx();
    let root = f.folder("proj");
    start(&f.home, &root);
    let ignore = root.join(".teff").join(".gitignore");
    let written = std::fs::read_to_string(&ignore).unwrap();
    assert_eq!(written.lines().collect::<Vec<_>>(), ["state/"]);

    for edited in ["state/\nnotes/\n# mine\n", "# state is tracked here\n"] {
        std::fs::write(&ignore, edited).unwrap();
        start(&f.home, &root);
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), edited);
    }

    let own = f.folder("own");
    std::fs::create_dir_all(own.join(".teff")).unwrap();
    std::fs::write(own.join(".teff").join(".gitignore"), "cache/\n").unwrap();
    start(&f.home, &own);
    assert_eq!(std::fs::read_to_string(own.join(".teff").join(".gitignore")).unwrap(), "cache/\n");
}

/// The fallback store of a refused folder, after checking the reason and where it lies.
fn refused(f: &Fx, dir: &Path, max_files: usize, why: &str) -> StorePaths {
    let (reason, paths) = match locate(dir, &f.home, max_files).unwrap() {
        Location::NoStore { reason, paths } => (reason, paths),
        Location::Store(found) => panic!("a store was made for {}: {found:?}", dir.display()),
    };
    assert!(reason.contains(why), "{reason}");
    let under = paths.state().strip_prefix(f.home.library()).unwrap_or_else(|_| panic!("not under library/: {paths:?}"));
    let first = under.components().next().unwrap().as_os_str().to_string_lossy().into_owned();
    let hash = first.strip_prefix("_none-").unwrap_or_else(|| panic!("{first}"));
    assert!(hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "{first}");
    paths
}

#[test]
fn no_store_in_home_root_or_large_plain_folder() {
    let f = fx();
    let user = f.base.join("user-home");
    let at_home = refused(&f, &user, MAX_FILES, "home folder");
    assert_eq!(refused(&f, &user, MAX_FILES, "home folder"), at_home, "the fallback is stable");
    assert!(!state_of(&user).exists());

    let drive = f.base.ancestors().last().unwrap().to_path_buf();
    let at_drive = refused(&f, &drive, MAX_FILES, "drive root");
    assert_ne!(at_drive, at_home);

    let big = f.folder("big");
    for i in 0..5 {
        std::fs::write(big.join(format!("f{i}.txt")), "x").unwrap();
    }
    refused(&f, &big, 3, "no git and more than 3 files");
    assert!(!big.join(".teff").exists(), "a refused folder is not written to");

    // With git the same folder has a store.
    std::fs::create_dir_all(big.join(".git")).unwrap();
    let Location::Store(found) = locate(&big, &f.home, 3).unwrap() else {
        panic!("a git folder has a store whatever its size")
    };
    assert!(same(found.paths.state(), &state_of(&big)), "{found:?}");
}

#[test]
fn application_id_is_checked() {
    let f = fx();
    let root = f.folder("proj");
    let found = start(&f.home, &root);
    let (memory, code) = (found.paths.memory_db(), found.paths.code_db());
    Db::open_as(&code, StoreKind::Code).map(drop).unwrap();
    let foreign = f.base.join("foreign.db");
    Connection::open(&foreign).unwrap().execute_batch("CREATE TABLE theirs (id INTEGER)").unwrap();

    for (path, kind) in [
        (&code, StoreKind::Memory),
        (&memory, StoreKind::Code),
        (&foreign, StoreKind::Memory),
        (&foreign, StoreKind::Code),
    ] {
        let message = match Db::open_as(path, kind) {
            Ok(_) => panic!("{} was opened as {kind:?}", path.display()),
            Err(e) => e.to_string(),
        };
        assert!(message.contains("not a teff store"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
    }
}

#[test]
fn relink_is_gone() {
    let source = include_str!("../src/library.rs");
    assert!(!source.contains("fn relink"), "Library still re-keys a project");

    let f = fx();
    let old = f.folder("proj");
    let first = start(&f.home, &old);
    let new = f.base.join("work").join("renamed");
    std::fs::rename(&old, &new).unwrap();
    assert_eq!(start(&f.home, &new).id, first.id);
    let lib = f.library();
    assert_eq!(lib.list().unwrap().len(), 1);
    let row = lib.get(&first.id).unwrap().unwrap();
    assert!(same(&row.path, &new), "{row:?}");
    assert_eq!(row.name, "renamed");
}

/// The id of 0.3.2: the first eight hex characters of the SHA-256 of the root.
fn old_id(root: &Path) -> String {
    Sha256::digest(root.to_string_lossy().as_bytes())[..4].iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn an_old_library_folder_is_left_alone() {
    if let Some(base) = std::env::var_os(OLD_BASE) {
        let base = PathBuf::from(base);
        start(&home_of(&base), &base.join("work").join("oldproj"));
        return;
    }
    let f = fx();
    let root = f.folder("oldproj");
    let name = format!("oldproj-{}", old_id(&root));
    let old = f.home.library().join(&name);
    std::fs::create_dir_all(old.join("handoffs")).unwrap();
    std::fs::create_dir_all(old.join("blobs")).unwrap();
    std::fs::write(old.join("handoffs").join("h.md"), "from before").unwrap();
    Connection::open(old.join("teff.db"))
        .unwrap()
        .execute_batch("CREATE TABLE sessions (id TEXT); INSERT INTO sessions VALUES ('old')")
        .unwrap();
    let before = snapshot(&old);

    let out = Command::new(std::env::current_exe().unwrap())
        .args(["an_old_library_folder_is_left_alone", "--exact", "--nocapture"])
        .env(OLD_BASE, &f.base)
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.contains("1 passed"), "the start failed: {said}");
    assert!(!said.contains(&name), "the old folder is named: {said}");
    assert_eq!(snapshot(&old), before, "the old folder changed");

    let state = state_of(&root);
    let db = Connection::open(state.join("memory.teffdb")).unwrap();
    let sessions: i64 = db.query_row("SELECT count(*) FROM sessions", [], |r| r.get(0)).unwrap();
    assert_eq!(sessions, 0, "the new store starts empty");
    assert!(!state.join("handoffs").join("h.md").exists(), "nothing is imported");
}

/// The registry of 0.3.2 after its three migrations.
const OLD_REGISTRY: &str = "
CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, last_opened INTEGER NOT NULL);
CREATE TABLE trust_pins (project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, file TEXT NOT NULL, sha256 TEXT NOT NULL, approved_at INTEGER NOT NULL, PRIMARY KEY (project_id, file));
CREATE TABLE project_modes (project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE, mode TEXT NOT NULL CHECK (mode IN ('manual', 'auto', 'yolo')), yolo_confirmed_at INTEGER, updated_at INTEGER NOT NULL);
CREATE TABLE permission_rules (project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, rule TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (project_id, rule));
CREATE TABLE project_settings (project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, key TEXT NOT NULL, value TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (project_id, key));
PRAGMA user_version = 3;
";

#[test]
fn an_old_registry_is_set_aside() {
    let f = fx();
    let root = f.folder("proj");
    let id = old_id(&root);
    let index = f.home.library().join("index.db");
    {
        let old = Connection::open(&index).unwrap();
        old.execute_batch(OLD_REGISTRY).unwrap();
        old.execute("INSERT INTO projects VALUES (?1, 'proj', ?2, 1, 1)", [&id, &root.display().to_string()]).unwrap();
        old.execute("INSERT INTO trust_pins VALUES (?1, '.teff/hooks/pre.sh', 'aaaa', 1)", [&id]).unwrap();
        old.execute("INSERT INTO project_modes VALUES (?1, 'yolo', 1, 1)", [&id]).unwrap();
    }

    let lib = Library::open(&f.home).expect("an old registry is set aside, not an error");
    assert!(lib.list().unwrap().is_empty(), "no row is carried over");
    drop(lib);
    let aside = || -> Vec<String> {
        names_in(&f.home.library()).into_iter().filter(|n| n.starts_with("index.db.old-")).collect()
    };
    let kept = aside();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let stamp = &kept[0]["index.db.old-".len()..];
    assert!(!stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()), "{kept:?}");
    let rows: i64 = Connection::open(f.home.library().join(&kept[0]))
        .unwrap()
        .query_row("SELECT count(*) FROM projects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1, "the old registry keeps its rows");

    let found = start(&f.home, &root);
    let lib = f.library();
    assert_eq!(lib.list().unwrap().len(), 1);
    assert_eq!(lib.pinned(&found.id, ".teff/hooks/pre.sh").unwrap(), None);
    assert_eq!(lib.mode(&found.id).unwrap(), None);
    assert!(lib.get(&id).unwrap().is_none());
    assert_eq!(aside(), kept, "the new registry is not set aside again");
}
