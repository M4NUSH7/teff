use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use teff_provider::key_migrate::{KeyMigration, migrate_default_key};
use teff_provider::keys::{KeychainBackend, OsVault};

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";
const K3: &str = "sk-fixture-third-key-0003";
const TAMPERED: &str = "sk-fixture-tampered-readback-9999";

/// A keychain in memory; `refuse` fails every write, `lie_after_set` reads back a wrong value for those accounts once they were written.
#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
    written: Arc<Mutex<BTreeSet<String>>>,
    refuse: bool,
    lie_after_set: Vec<String>,
}

impl FakeKeychain {
    fn with(entries: &[(&str, &str)]) -> Self {
        let keychain = FakeKeychain::default();
        for (account, key) in entries {
            keychain.entries.lock().unwrap().insert((*account).into(), (*key).into());
        }
        keychain
    }

    fn snapshot(&self) -> BTreeMap<String, String> {
        self.entries.lock().unwrap().clone()
    }

    fn accounts(&self) -> Vec<String> {
        self.snapshot().into_keys().collect()
    }

    fn value(&self, account: &str) -> Option<String> {
        self.snapshot().remove(account)
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, account: &str) -> Option<String> {
        if self.lie_after_set.iter().any(|a| a == account) && self.written.lock().unwrap().contains(account) {
            return Some(TAMPERED.into());
        }
        self.entries.lock().unwrap().get(account).cloned()
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        if self.refuse {
            return Err("keychain: no secret service".into());
        }
        self.entries.lock().unwrap().insert(account.into(), key.into());
        self.written.lock().unwrap().insert(account.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        Ok(self.entries.lock().unwrap().remove(account).is_some())
    }
}

/// A keychain that fails the test on any call.
struct PanicKeychain;

impl KeychainBackend for PanicKeychain {
    fn get(&self, _account: &str) -> Option<String> {
        panic!("the keychain was read");
    }

    fn set(&self, _account: &str, _key: &str) -> Result<(), String> {
        panic!("the keychain was written");
    }

    fn delete(&self, _account: &str) -> Result<bool, String> {
        panic!("the keychain was deleted from");
    }
}

/// A folder shaped like a home under the system temp dir, removed on drop.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("teff-key-migration-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(dir.join("home")).unwrap();
        Home(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("home").join("credentials.json")
    }

    fn marker(&self) -> PathBuf {
        self.0.join("home").join("key-migration.json")
    }

    fn write_file(&self, entries: &[(&str, &str)]) {
        let map: BTreeMap<&str, &str> = entries.iter().copied().collect();
        std::fs::write(self.file(), serde_json::to_string_pretty(&map).unwrap()).unwrap();
    }

    fn read_file(&self) -> BTreeMap<String, String> {
        serde_json::from_str(&std::fs::read_to_string(self.file()).unwrap()).unwrap()
    }

    fn vault(&self, keychain: &FakeKeychain) -> OsVault {
        OsVault::with_keychain(self.file(), Box::new(keychain.clone()))
    }

    fn marker_json(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.marker()).expect("the marker was written")).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

fn run(home: &Home, vault: &OsVault, list: &[&str]) -> KeyMigration {
    migrate_default_key(vault, &ids(list), &home.marker()).expect("the migration ran")
}

#[test]
fn keychain_key_moves_to_default() {
    let home = Home::new();
    let keychain = FakeKeychain::with(&[("openrouter", K1)]);
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["openrouter", "openrouter"]);
    assert_eq!(result.moved, ["openrouter"]);
    assert!(result.conflicts.is_empty() && result.failed.is_empty(), "{result:?}");
    assert_eq!(keychain.accounts(), ["openrouter:default"]);
    assert_eq!(keychain.value("openrouter:default").as_deref(), Some(K1));
    let marker = home.marker_json();
    assert_eq!(marker["done"], true);
    assert_eq!(marker["moved"], serde_json::json!(["openrouter"]));
}

#[test]
fn file_key_moves_to_default() {
    let home = Home::new();
    let keychain = FakeKeychain { refuse: true, ..Default::default() };
    home.write_file(&[("vercel", K1), ("zeta", K2), ("openrouter:work", K3)]);
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["vercel"]);
    assert_eq!(result.moved, ["vercel"], "{result:?}");
    let want: BTreeMap<String, String> =
        [("vercel:default", K1), ("zeta", K2), ("openrouter:work", K3)].iter().map(|(a, k)| ((*a).into(), (*k).into())).collect();
    assert_eq!(home.read_file(), want);
    assert!(home.marker().exists());
}

#[test]
fn read_back_failure_keeps_the_old_key() {
    let home = Home::new();
    let keychain = FakeKeychain { lie_after_set: vec!["p:default".into()], ..FakeKeychain::with(&[("p", K1)]) };
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["p"]);
    assert!(result.moved.is_empty(), "{result:?}");
    assert_eq!(result.failed.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["p"]);
    assert_eq!(keychain.value("p").as_deref(), Some(K1), "the legacy key stays");
    assert!(!home.marker().exists(), "a failed run writes no marker");
}

#[test]
fn write_failure_keeps_the_old_key() {
    let home = Home::new();
    let keychain = FakeKeychain { refuse: true, ..FakeKeychain::with(&[("p", K1)]) };
    std::fs::write(home.file(), "this is not json").unwrap();
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["p"]);
    assert!(result.moved.is_empty(), "{result:?}");
    assert!(!result.failed.is_empty(), "{result:?}");
    assert_eq!(keychain.value("p").as_deref(), Some(K1), "the legacy key stays");
    assert_eq!(std::fs::read(home.file()).unwrap(), b"this is not json");
    assert!(!home.marker().exists());
}

#[test]
fn equal_existing_default_deletes_only_the_legacy_copy() {
    let home = Home::new();
    let keychain = FakeKeychain::with(&[("p", K1), ("p:default", K1)]);
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["p"]);
    assert_eq!(result.moved, ["p"], "{result:?}");
    assert_eq!(keychain.accounts(), ["p:default"]);
    assert_eq!(keychain.value("p:default").as_deref(), Some(K1));
    assert!(home.marker().exists());
}

#[test]
fn different_existing_default_is_a_conflict() {
    let home = Home::new();
    let keychain = FakeKeychain::with(&[("p", K1), ("p:default", K2)]);
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["p"]);
    assert_eq!(result.conflicts, ["p"], "{result:?}");
    assert!(result.moved.is_empty() && result.failed.is_empty(), "{result:?}");
    assert_eq!(keychain.value("p").as_deref(), Some(K1));
    assert_eq!(keychain.value("p:default").as_deref(), Some(K2));
    assert_eq!(home.marker_json()["conflicts"], serde_json::json!(["p"]));
}

#[test]
fn marker_makes_it_a_no_op() {
    let home = Home::new();
    std::fs::write(home.marker(), "{\"done\": true}").unwrap();
    home.write_file(&[("p", K1)]);
    let before = std::fs::read(home.file()).unwrap();
    let vault = OsVault::with_keychain(home.file(), Box::new(PanicKeychain));
    let result = migrate_default_key(&vault, &ids(&["p", "q"]), &home.marker()).unwrap();
    assert_eq!(result, KeyMigration::default());
    assert_eq!(std::fs::read(home.file()).unwrap(), before, "the credentials file is untouched");
}

#[test]
fn second_run_changes_nothing() {
    let home = Home::new();
    let keychain = FakeKeychain::with(&[("a", K1)]);
    home.write_file(&[("b", K2), ("zeta", K3)]);
    let vault = home.vault(&keychain);
    let first = run(&home, &vault, &["a", "b"]);
    assert_eq!(first.moved, ["a", "b"], "{first:?}");
    let (keys, file) = (keychain.snapshot(), home.read_file());
    std::fs::remove_file(home.marker()).unwrap();
    let second = run(&home, &vault, &["a", "b"]);
    assert!(second.moved.is_empty() && second.conflicts.is_empty() && second.failed.is_empty(), "{second:?}");
    assert_eq!((keychain.snapshot(), home.read_file()), (keys, file));
}

#[test]
fn no_key_text_in_any_output() {
    let forbidden = [K1, K2, K3, TAMPERED];
    let no_key = |what: &str, text: &str| {
        for key in forbidden {
            assert!(!text.contains(key), "{what} holds a key: {text}");
        }
    };

    let home = Home::new();
    let keychain = FakeKeychain::with(&[("ok", K1), ("conf", K2), ("conf:default", K3)]);
    let vault = home.vault(&keychain);
    let clean = run(&home, &vault, &["ok", "conf"]);
    no_key("the result", &format!("{clean:?}"));
    no_key("the marker", &std::fs::read_to_string(home.marker()).expect("the marker was written"));

    let home = Home::new();
    let keychain = FakeKeychain { lie_after_set: vec!["bad:default".into()], ..FakeKeychain::with(&[("bad", K1), ("fine", K2)]) };
    let vault = home.vault(&keychain);
    let result = migrate_default_key(&vault, &ids(&["bad", "fine"]), &home.marker());
    no_key("the result", &format!("{result:?}"));
    let failed = result.expect("the migration ran").failed;
    assert!(!failed.is_empty());
    for (id, reason) in failed {
        assert!(!reason.is_empty(), "{id}: an empty reason");
        no_key("a failure reason", &reason);
    }
}

#[test]
fn unknown_id_is_not_found_and_not_harmed() {
    let home = Home::new();
    let keychain = FakeKeychain::with(&[("mystery", K1), ("p", K2)]);
    let vault = home.vault(&keychain);
    let result = run(&home, &vault, &["p"]);
    assert_eq!(result.moved, ["p"], "{result:?}");
    assert_eq!(keychain.value("mystery").as_deref(), Some(K1));
    assert_eq!(keychain.value("mystery:default"), None);
    assert!(!result.moved.iter().any(|id| id == "mystery"));
}
