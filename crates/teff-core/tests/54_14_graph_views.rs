//! The parsed facts of a file are kept by its blob id; a checkout and a worktree are views over them.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use teff_core::index::parse_cache::{EXTRACTOR_VERSION, Extraction};
use teff_core::index::{CodeIndex, Lang, facts, view};
use teff_store::{Db, StoreKind, StorePaths, now_ms};

const DAY_MS: i64 = 86_400_000;

fn run_git(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = run_git(root, args);
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn write(root: &Path, path: &str, text: &str) {
    std::fs::write(root.join(path), text).unwrap();
}

fn commit(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

struct Repo {
    tmp: tempfile::TempDir,
    root: PathBuf,
    code: Arc<Db>,
}

fn repo(files: &[(&str, &str)]) -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    for (path, text) in files {
        write(&root, path, text);
    }
    commit(&root, "first");
    let store = tmp.path().join("store");
    let code = Arc::new(Db::open_as(&StorePaths::at(&store).code_db(), StoreKind::Code).unwrap());
    Repo { tmp, root, code }
}

impl Repo {
    /// A session start on `root`: a fresh index handle whose view is reconciled.
    fn session(&self, root: &Path) -> (CodeIndex, view::ViewCounts) {
        let index = CodeIndex::open(self.code.clone(), root.to_path_buf()).unwrap();
        let counts = view::reconcile(&index).unwrap();
        (index, counts)
    }

    fn worktree(&self, branch: &str) -> PathBuf {
        let path = self.tmp.path().join(branch);
        git(&self.root, &["worktree", "add", "-q", path.to_str().unwrap(), "-b", branch]);
        path
    }

    fn count(&self, sql: &str) -> i64 {
        let sql = sql.to_string();
        self.code.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
    }
}

fn found(index: &CodeIndex, name: &str) -> bool {
    index.find(name, 20).unwrap().iter().any(|s| s.name == name)
}

#[test]
fn a_blob_is_parsed_once() {
    let same = "pub fn same() {}\n";
    let r = repo(&[("a.rs", same), ("b.rs", same)]);
    let (main, first) = r.session(&r.root);
    assert_eq!(first.parsed, 1, "two files with one content: {first:?}");
    assert_eq!(main.find("same", 20).unwrap().len(), 2, "one symbol per path");
    let side = r.worktree("side");
    let (_, second) = r.session(&side);
    assert_eq!(second.parsed, 0, "a second view parses nothing: {second:?}");
    assert!(second.reused >= 1, "{second:?}");
    assert_eq!(r.count("SELECT count(*) FROM facts"), 1);
}

#[test]
fn a_checkout_parses_only_new_content() {
    let files: Vec<(String, String)> = (0..6).map(|i| (format!("f{i}.rs"), format!("pub fn main{i}() {{}}\n"))).collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
    let r = repo(&refs);
    git(&r.root, &["switch", "-q", "-c", "other"]);
    for i in 0..3 {
        write(&r.root, &format!("f{i}.rs"), &format!("pub fn other{i}() {{}}\n"));
    }
    commit(&r.root, "other");
    git(&r.root, &["switch", "-q", "main"]);
    let (index, first) = r.session(&r.root);
    assert_eq!(first.parsed, 6, "{first:?}");

    git(&r.root, &["switch", "-q", "other"]);
    let switched = view::reconcile(&index).unwrap();
    assert_eq!(switched.parsed, 3, "only the three changed files are new content: {switched:?}");
    assert!(switched.replaced > 0, "{switched:?}");
    assert!(found(&index, "other0") && !found(&index, "main0"));

    git(&r.root, &["switch", "-q", "main"]);
    let back = view::reconcile(&index).unwrap();
    assert_eq!(back.parsed, 0, "both contents are known: {back:?}");
    assert!(found(&index, "main0") && !found(&index, "other0"));
}

#[test]
fn a_worktree_is_its_own_view() {
    let r = repo(&[("a.rs", "pub fn shared() {}\n")]);
    let (main, _) = r.session(&r.root);
    let side = r.worktree("side");
    write(&side, "a.rs", "pub fn shared() {}\npub fn only_in_worktree() {}\n");
    let (other, _) = r.session(&side);
    assert!(found(&other, "only_in_worktree"), "the uncommitted edit is seen in its worktree");
    view::reconcile(&main).unwrap();
    assert!(!found(&main, "only_in_worktree"), "and not from the main checkout");
    assert!(found(&main, "shared"));
    assert_ne!(main.view(), other.view());
}

#[test]
fn a_merge_needs_no_index_merge() {
    let r = repo(&[("shared.rs", "pub fn shared() {}\n"), ("other.rs", "pub fn other() {}\n")]);
    git(&r.root, &["switch", "-q", "-c", "side"]);
    write(&r.root, "shared.rs", "pub fn from_side() {}\n");
    commit(&r.root, "side");
    git(&r.root, &["switch", "-q", "main"]);
    write(&r.root, "shared.rs", "pub fn from_main() {}\n");
    commit(&r.root, "main");
    let (index, _) = r.session(&r.root);

    assert!(!run_git(&r.root, &["merge", "--no-edit", "side"]).status.success(), "the merge conflicts");
    write(&r.root, "shared.rs", "pub fn resolved() {}\n");
    commit(&r.root, "merge");
    let counts = view::reconcile(&index).unwrap();
    assert_eq!(counts.parsed, 1, "only the resolved file is new content: {counts:?}");
    assert!(found(&index, "resolved") && !found(&index, "from_main") && !found(&index, "from_side"));
}

#[test]
fn the_agent_sees_only_its_view() {
    let r = repo(&[("here.rs", "pub fn here() {}\n")]);
    git(&r.root, &["switch", "-q", "-c", "side"]);
    write(&r.root, "only.rs", "pub fn only_there() {}\n");
    commit(&r.root, "side");
    let (index, _) = r.session(&r.root);
    assert!(found(&index, "only_there"), "seen while its branch is checked out");

    git(&r.root, &["switch", "-q", "main"]);
    view::reconcile(&index).unwrap();
    assert!(!found(&index, "only_there"), "a symbol of another branch is not found");
    assert!(index.file_symbols("only.rs").unwrap().is_empty());
    assert!(found(&index, "here"));
}

#[test]
fn a_gone_worktree_is_dropped() {
    let r = repo(&[("a.rs", "pub fn kept() {}\n")]);
    r.session(&r.root);
    let side = r.worktree("side");
    write(&side, "b.rs", "pub fn leaves() {}\n");
    let (other, _) = r.session(&side);
    let gone = other.view();
    drop(other);
    std::fs::remove_dir_all(&side).unwrap();

    let (main, _) = r.session(&r.root);
    assert_eq!(r.count("SELECT count(*) FROM views"), 1, "only the main checkout is left");
    for table in ["view_files", "symbols", "index_files"] {
        assert_eq!(r.count(&format!("SELECT count(*) FROM {table} WHERE view = {gone}")), 0, "{table}");
    }
    let blob = git(&r.root, &["rev-parse", "HEAD:a.rs"]);
    assert_eq!(r.count(&format!("SELECT count(*) FROM facts WHERE blob = '{blob}'")), 1, "shared facts stay");
    assert!(found(&main, "kept"));
}

#[test]
fn old_unreferenced_facts_are_collected() {
    let r = repo(&[("a.rs", "pub fn kept() {}\n")]);
    r.session(&r.root);
    let (loose, held, sha) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let bytes = facts::encode(&Extraction::of("pub fn old() {}\n", Lang::Rust));
    let old = now_ms() - 31 * DAY_MS;
    let (l, h, s) = (loose.clone(), held.clone(), sha.clone());
    r.code
        .write(move |tx| {
            for blob in [&l, &h] {
                tx.execute(
                    "INSERT INTO facts (blob, version, lang, facts, at) VALUES (?1, ?2, 'rust', ?3, ?4)",
                    (blob, EXTRACTOR_VERSION, &bytes, old),
                )?;
            }
            tx.execute("INSERT INTO h_commits (sha, at, subject) VALUES (?1, ?2, 'gone')", (&s, old))?;
            tx.execute("INSERT INTO h_files (sha, path, kind, new_blob) VALUES (?1, 'gone.rs', 'added', ?2)", (&s, &h))?;
            Ok(())
        })
        .unwrap();

    r.session(&r.root);
    assert_eq!(r.count(&format!("SELECT count(*) FROM facts WHERE blob = '{loose}'")), 0, "old and unreferenced");
    assert_eq!(r.count(&format!("SELECT count(*) FROM facts WHERE blob = '{held}'")), 1, "a history row refers to it");
}

#[test]
fn an_uncommitted_file_has_gits_blob_id() {
    let r = repo(&[("a.rs", "pub fn before() {}\n")]);
    write(&r.root, "a.rs", "pub fn after() {}\n");
    write(&r.root, "new.rs", "pub fn untracked() {}\n");
    let (index, _) = r.session(&r.root);
    for path in ["a.rs", "new.rs"] {
        let want = git(&r.root, &["hash-object", path]);
        let view = index.view();
        let stored: String = r
            .code
            .read(move |c| Ok(c.query_row("SELECT blob FROM view_files WHERE view = ?1 AND path = ?2", (view, path), |row| row.get(0))?))
            .unwrap();
        assert_eq!(stored, want, "{path}");
    }
}
