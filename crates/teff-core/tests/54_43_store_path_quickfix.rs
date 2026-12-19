//! A code file is set aside only when it is damaged; one that cannot be opened stays where it is.

use teff_core::index::open_code;
use teff_store::StorePaths;

fn set_aside_files(paths: &StorePaths) -> usize {
    std::fs::read_dir(paths.state())
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().contains(".bad-"))
        .count()
}

#[test]
fn a_code_file_that_cannot_be_opened_is_left_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = StorePaths::at(tmp.path().to_path_buf());
    std::fs::create_dir(paths.code_db()).unwrap();

    assert!(open_code(&paths).is_err());
    assert!(paths.code_db().is_dir());
    assert_eq!(set_aside_files(&paths), 0);
}

#[test]
fn a_damaged_code_file_is_set_aside_and_made_again() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = StorePaths::at(tmp.path().to_path_buf());
    std::fs::write(paths.code_db(), [0x5a_u8; 64]).unwrap();

    let store = open_code(&paths).unwrap();
    assert!(store.rebuilt);
    assert_eq!(set_aside_files(&paths), 1);
}
