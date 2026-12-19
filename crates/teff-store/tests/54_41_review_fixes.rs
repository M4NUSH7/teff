//! A folder that gets no store is never written to and keeps one registry row.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use teff_store::project::{canonical, discover, without_store};
use teff_store::{Library, Location, StorePaths, TeffHome, locate};
use tempfile::TempDir;

struct Fx {
    _tmp: TempDir,
    base: PathBuf,
    home: TeffHome,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path()).unwrap();
    std::fs::create_dir_all(base.join("user-home")).unwrap();
    let home = TeffHome::at_with_user_home(base.join("teff-home"), base.join("user-home"));
    home.ensure().unwrap();
    Fx { _tmp: tmp, base, home }
}

impl Fx {
    fn folder(&self, name: &str) -> PathBuf {
        let dir = self.base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

/// The first twelve hex characters of the SHA-256 of the path.
fn id_of_path(root: &Path) -> String {
    Sha256::digest(root.to_string_lossy().as_bytes())[..6].iter().map(|b| format!("{b:02x}")).collect()
}

fn no_store(home: &TeffHome, dir: &Path, max_files: usize) -> (String, StorePaths) {
    match locate(dir, home, max_files).unwrap() {
        Location::NoStore { reason, paths } => (reason, paths),
        Location::Store(found) => panic!("a store was made for {}: {found:?}", dir.display()),
    }
}

#[test]
fn a_folder_without_an_id_file_has_the_id_of_its_path() {
    let f = fx();
    let user = f.base.join("user-home");
    let project = discover(&user).unwrap();
    assert_eq!(project.id, id_of_path(&user));

    let library = Library::open(&f.home).unwrap();
    library.touch(&project).unwrap();
    library.touch(&discover(&user).unwrap()).unwrap();
    let rows = library.list().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].id, id_of_path(&user));
    assert!(!user.join(".teff").exists(), "nothing is written in the home folder");
}

#[test]
fn a_refused_folder_is_registered_and_not_written_to() {
    let f = fx();
    let big = f.folder("big");
    for i in 0..5 {
        std::fs::write(big.join(format!("f{i}.txt")), "x").unwrap();
    }
    let (_, paths) = no_store(&f.home, &big, 3);
    let library = Library::open(&f.home).unwrap();
    for _ in 0..2 {
        library.touch_without_store(&without_store(discover(&big).unwrap())).unwrap();
    }

    assert!(!big.join(".teff").exists(), "a refused folder is not written to");
    let rows = library.list().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].id, id_of_path(&big));
    assert_eq!(library.store_dir(&rows[0].path), paths.state());
}

#[test]
fn a_store_folder_that_cannot_be_made_is_no_store() {
    let f = fx();
    let root = f.folder("proj");
    std::fs::write(root.join(".teff"), "a plain file").unwrap();

    let (reason, paths) = no_store(&f.home, &root, 20_000);
    assert!(reason.contains(".teff"), "the folder is named: {reason}");
    assert!(paths.state().starts_with(f.home.library()), "{paths:?}");
    assert_eq!(std::fs::read_to_string(root.join(".teff")).unwrap(), "a plain file");
    assert_eq!(discover(&root).unwrap().id, id_of_path(&root));
}
