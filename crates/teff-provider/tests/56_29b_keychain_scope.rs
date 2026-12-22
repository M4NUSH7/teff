//! Keychain service names are scoped per teff home; the default home keeps `teff`. No keychain is touched.

use std::path::PathBuf;

use teff_provider::keys::service_for;

#[test]
fn the_default_home_keeps_the_service_teff() {
    let home = std::env::home_dir().expect("a user home").join(".teff");
    assert_eq!(service_for(&home), "teff");
}

#[test]
fn two_homes_give_two_service_names() {
    let base: PathBuf = std::env::temp_dir().join("teff-56-29b");
    let (one, two) = (service_for(&base.join("one")), service_for(&base.join("two")));
    assert_ne!(one, two);
    assert_ne!(one, "teff");
    assert_ne!(two, "teff");
    assert_eq!(one, service_for(&base.join("one")), "the name of a home is stable");
}

#[cfg(windows)]
#[test]
fn letter_case_does_not_change_the_service_name() {
    let home = std::env::home_dir().expect("a user home").join(".teff");
    assert_eq!(service_for(&PathBuf::from(home.to_string_lossy().to_uppercase())), "teff");
    let work = std::env::temp_dir().join("teff-56-29b").join("Work");
    assert_eq!(service_for(&work), service_for(&PathBuf::from(work.to_string_lossy().to_lowercase())));
}
