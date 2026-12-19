//! Project ids shown as `proj:<id>`: the display form, both forms accepted by the library, stored ids and folder names unchanged.

use teff_store::{Library, TeffHome, project};

const ID: &str = "1a2b3c4d5e6f";

struct Fixture {
    dir: tempfile::TempDir,
    lib: Library,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = TeffHome::at(dir.path().join(".teff"));
    home.ensure().unwrap();
    let lib = Library::open(&home).unwrap();
    Fixture { dir, lib }
}

/// A project registered under the fixed id, whatever its root hashes to.
fn register(f: &Fixture, name: &str) {
    let root = f.dir.path().join("work").join(name);
    std::fs::create_dir_all(&root).unwrap();
    let mut p = project::discover(&root).unwrap();
    p.id = ID.to_string();
    p.name = name.to_string();
    f.lib.touch(&p).unwrap();
}

#[test]
fn shown_and_strip_round_trip() {
    assert_eq!(project::shown(ID), "proj:1a2b3c4d5e6f");
    assert_eq!(project::strip(&project::shown(ID)), ID);
    assert_eq!(project::strip(ID), ID);
    assert_eq!(project::strip("alpha"), "alpha");
}

#[test]
fn library_get_accepts_both_forms() {
    let f = fixture();
    register(&f, "alpha");
    let bare = f.lib.get(ID).unwrap().expect("the bare id finds the project");
    let typed = f.lib.get("proj:1a2b3c4d5e6f").unwrap().expect("the prefixed id finds the project");
    assert_eq!(typed, bare);
    let by_name = f.lib.get("alpha").unwrap().expect("the name still finds the project");
    assert_eq!(by_name, bare);
    assert!(f.lib.get("proj:ffffffffffff").unwrap().is_none());
}

#[test]
fn folder_name_unchanged() {
    assert_eq!(project::folder_name("teff", ID), "teff-1a2b3c4d5e6f");
}

#[test]
fn stored_id_unchanged() {
    let f = fixture();
    register(&f, "alpha");
    let listed = f.lib.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, ID, "the registry keeps the bare id");
    let typed = f.lib.get("proj:1a2b3c4d5e6f").unwrap().expect("found by the prefixed id");
    assert_eq!(typed.id, ID, "a lookup by the prefixed id returns the stored row");
    assert!(f.dir.path().join(".teff").join("library").join("alpha-1a2b3c4d5e6f").is_dir());
}
