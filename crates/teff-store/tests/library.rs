use std::path::{Path, PathBuf};

use teff_store::{Library, ProjectRef, StoreError, TeffHome, project};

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

impl Fixture {
    fn project(&self, rel: &str) -> ProjectRef {
        let root = self.dir.path().join("work").join(rel);
        std::fs::create_dir_all(&root).unwrap();
        project::discover(&root).unwrap()
    }

    fn library_dir(&self) -> PathBuf {
        self.dir.path().join(".teff").join("library")
    }
}

fn pause() {
    std::thread::sleep(std::time::Duration::from_millis(5));
}

#[test]
fn touch_registers_creates_the_folder_and_updates_last_opened() {
    let f = fixture();
    let p = f.project("alpha");
    let folder = f.lib.touch(&p).unwrap();
    assert_eq!(folder, f.library_dir().join(format!("alpha-{}", p.id)));
    assert!(folder.join("blobs").is_dir());
    assert!(folder.join("handoffs").is_dir());

    let first = f.lib.get(&p.id).unwrap().unwrap();
    assert_eq!(first.path, p.root);
    assert_eq!(first.created_at, first.last_opened);
    pause();
    f.lib.touch(&p).unwrap();
    let second = f.lib.get(&p.id).unwrap().unwrap();
    assert_eq!(second.created_at, first.created_at);
    assert!(second.last_opened > first.last_opened);
    assert_eq!(f.lib.list().unwrap().len(), 1);
}

#[test]
fn list_is_most_recent_first() {
    let f = fixture();
    let (a, b) = (f.project("a"), f.project("b"));
    f.lib.touch(&a).unwrap();
    pause();
    f.lib.touch(&b).unwrap();
    let names: Vec<_> = f.lib.list().unwrap().into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["b", "a"]);
    pause();
    f.lib.touch(&a).unwrap();
    let names: Vec<_> = f.lib.list().unwrap().into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["a", "b"]);
}

#[test]
fn get_by_id_by_name_and_missing() {
    let f = fixture();
    let p = f.project("beta");
    f.lib.touch(&p).unwrap();
    assert_eq!(f.lib.get(&p.id).unwrap().unwrap().name, "beta");
    assert_eq!(f.lib.get("beta").unwrap().unwrap().id, p.id);
    assert!(f.lib.get("nope").unwrap().is_none());
}

#[test]
fn two_projects_with_one_name_is_an_error_listing_both_ids() {
    let f = fixture();
    let (x, y) = (f.project("one/same"), f.project("two/same"));
    f.lib.touch(&x).unwrap();
    f.lib.touch(&y).unwrap();
    match f.lib.get("same") {
        Err(e @ StoreError::Ambiguous { .. }) => {
            let msg = e.to_string();
            assert!(msg.contains(&x.id) && msg.contains(&y.id), "{msg}");
        }
        other => panic!("expected ambiguity, got {other:?}"),
    }
    // Ids still resolve.
    assert_eq!(f.lib.get(&x.id).unwrap().unwrap().id, x.id);
}

#[test]
fn relink_gives_a_new_id_moves_the_folder_and_keeps_pins() {
    let f = fixture();
    let p = f.project("old/proj");
    let old_folder = f.lib.touch(&p).unwrap();
    std::fs::write(old_folder.join("handoffs").join("h.md"), "kept").unwrap();
    f.lib.pin(&p.id, ".teff/hooks/pre.sh", "aaaa").unwrap();

    let new_root = f.dir.path().join("work").join("new").join("Moved");
    std::fs::create_dir_all(&new_root).unwrap();
    let row = f.lib.relink("proj", &new_root).unwrap();

    let canonical = project::canonical(&new_root).unwrap();
    assert_eq!(row.id, project::project_id(&canonical));
    assert_ne!(row.id, p.id);
    assert_eq!(row.name, "moved");
    assert_eq!(row.path, canonical);
    assert!(!old_folder.exists());
    let new_folder = f.lib.folder(&row);
    assert_eq!(
        std::fs::read_to_string(new_folder.join("handoffs").join("h.md")).unwrap(),
        "kept"
    );
    assert!(f.lib.get(&p.id).unwrap().is_none());
    assert_eq!(
        f.lib
            .pinned(&row.id, ".teff/hooks/pre.sh")
            .unwrap()
            .as_deref(),
        Some("aaaa")
    );
    assert!(f.lib.pinned(&p.id, ".teff/hooks/pre.sh").unwrap().is_none());
}

#[test]
fn relink_of_an_unknown_project_is_not_found() {
    let f = fixture();
    assert!(matches!(
        f.lib.relink("ghost", Path::new(".")),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn remove_deletes_row_pins_and_folder() {
    let f = fixture();
    let p = f.project("gamma");
    let folder = f.lib.touch(&p).unwrap();
    f.lib.pin(&p.id, "TEFF.md", "bbbb").unwrap();
    f.lib.remove("gamma").unwrap();
    assert!(!folder.exists());
    assert!(f.lib.get(&p.id).unwrap().is_none());
    assert!(f.lib.pinned(&p.id, "TEFF.md").unwrap().is_none());
    assert!(matches!(
        f.lib.remove("gamma"),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn a_folder_that_stays_keeps_its_row() {
    let f = fixture();
    let p = f.project("stuck");
    let folder = f.lib.touch(&p).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::write(&folder, "not a folder").unwrap();
    assert!(f.lib.remove("stuck").is_err());
    assert!(f.lib.get(&p.id).unwrap().is_some());
    std::fs::remove_file(&folder).unwrap();
    f.lib.remove("stuck").unwrap();
    assert!(f.lib.get(&p.id).unwrap().is_none());
}

#[test]
fn pin_and_pinned_replace_per_file() {
    let f = fixture();
    let p = f.project("delta");
    f.lib.touch(&p).unwrap();
    assert!(f.lib.pinned(&p.id, "a").unwrap().is_none());
    f.lib.pin(&p.id, "a", "1111").unwrap();
    f.lib.pin(&p.id, "b", "2222").unwrap();
    f.lib.pin(&p.id, "a", "3333").unwrap();
    assert_eq!(f.lib.pinned(&p.id, "a").unwrap().as_deref(), Some("3333"));
    assert_eq!(f.lib.pinned(&p.id, "b").unwrap().as_deref(), Some("2222"));
    // A pin needs a registered project.
    assert!(f.lib.pin("00000000", "a", "1").is_err());
}

#[test]
fn reopening_the_library_keeps_the_rows() {
    let f = fixture();
    let p = f.project("eps");
    f.lib.touch(&p).unwrap();
    let again = Library::open(&TeffHome::at(f.dir.path().join(".teff"))).unwrap();
    assert_eq!(again.get("eps").unwrap().unwrap().id, p.id);
}
