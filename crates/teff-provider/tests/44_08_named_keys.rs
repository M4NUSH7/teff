use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use teff_provider::keys::{
    DEFAULT_KEY, KeySource, KeyStore, KeyVault, KeychainBackend, OsVault, Secret, Stored, account, lookup_named_with,
    lookup_with, tag, valid_name,
};

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";

/// A keychain in memory; `refuse` makes every write fail, like a locked or absent keychain.
#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
    refuse: bool,
}

impl FakeKeychain {
    fn accounts(&self) -> Vec<String> {
        self.entries.lock().unwrap().keys().cloned().collect()
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, account: &str) -> Option<String> {
        self.entries.lock().unwrap().get(account).cloned()
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        if self.refuse {
            return Err("keychain: no secret service".into());
        }
        self.entries.lock().unwrap().insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        Ok(self.entries.lock().unwrap().remove(account).is_some())
    }
}

/// A folder under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("teff-named-keys-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("home").join("credentials.json")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn vault(scratch: &Scratch, keychain: &FakeKeychain) -> OsVault {
    OsVault::with_keychain(scratch.file(), Box::new(keychain.clone()))
}

fn secret(key: &str) -> Secret {
    Secret::new(key)
}

#[test]
fn account_and_name_rules() {
    assert_eq!(account("openrouter", "work"), "openrouter:work");
    assert_eq!(DEFAULT_KEY, "default");
    for ok in ["a", "work-1", "A_b"] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in ["", "a b", "a:b"] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    assert!(valid_name(&"n".repeat(32)));
    assert!(!valid_name(&"n".repeat(33)));
}

#[test]
fn tag_is_eight_hex_of_sha256() {
    assert_eq!(tag(&secret("abc")), "ba7816bf");
    let shown = tag(&secret(K1));
    assert_eq!(shown.len(), 8);
    assert!(shown.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(!K1.contains(&shown) && !shown.contains(K1));
}

#[test]
fn first_key_is_default_and_active() {
    let scratch = Scratch::new();
    let vault = vault(&scratch, &FakeKeychain::default());
    vault.set("p", &secret(K1)).unwrap();
    assert_eq!(vault.names("p"), ["default"]);
    assert_eq!(vault.active("p"), "default");
    assert_eq!(KeyStore::get(&vault, "p").as_deref(), Some(K1));
}

#[test]
fn two_keys_and_a_switch() {
    let scratch = Scratch::new();
    let vault = vault(&scratch, &FakeKeychain::default());
    vault.set_named("p", "default", &secret(K1)).unwrap();
    vault.set_named("p", "work", &secret(K2)).unwrap();
    assert_eq!(vault.active("p"), "default");
    assert_eq!(vault.names("p"), ["default", "work"]);
    vault.set_active("p", "work").unwrap();
    assert_eq!(KeyStore::get(&vault, "p").as_deref(), Some(K2));
    assert_eq!(vault.get_named("p", "default").as_deref(), Some(K1));
    assert!(vault.set_active("p", "nope").unwrap_err().contains("no key named nope"));
}

#[test]
fn keychain_account_is_provider_colon_name() {
    let scratch = Scratch::new();
    let keychain = FakeKeychain::default();
    let vault = vault(&scratch, &keychain);
    vault.set_named("p", "default", &secret(K1)).unwrap();
    vault.set_named("p", "work", &secret(K2)).unwrap();
    assert_eq!(keychain.accounts(), ["p:default", "p:work"]);
}

#[test]
fn file_fallback_uses_the_same_accounts() {
    let scratch = Scratch::new();
    let keychain = FakeKeychain { refuse: true, ..Default::default() };
    let vault = vault(&scratch, &keychain);
    let stored = vault.set_named("p", "default", &secret(K1)).unwrap();
    assert_eq!(stored, Stored::File(scratch.file()));
    vault.set_named("p", "work", &secret(K2)).unwrap();
    let text = std::fs::read_to_string(scratch.file()).unwrap();
    let file: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
    assert_eq!(file.keys().collect::<Vec<_>>(), ["p:default", "p:work"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(scratch.file()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let index = std::fs::read_to_string(vault.names_file()).unwrap();
    assert!(!index.contains(K1) && !index.contains(K2), "the index holds no key text");
    assert!(index.contains("work"));
}

#[test]
fn delete_removes_every_name() {
    let scratch = Scratch::new();
    let keychain = FakeKeychain::default();
    let vault = vault(&scratch, &keychain);
    vault.set_named("p", "default", &secret(K1)).unwrap();
    vault.set_named("p", "work", &secret(K2)).unwrap();
    assert_eq!(vault.delete("p"), Ok(true));
    assert!(vault.names("p").is_empty());
    assert_eq!(KeyStore::get(&vault, "p"), None);
    assert!(keychain.accounts().is_empty());
    assert!(vault.stored_ids().iter().all(|id| !id.starts_with("p:")));
    let index = std::fs::read_to_string(vault.names_file()).unwrap_or_default();
    assert!(!index.contains("\"p\""), "{index}");
    assert_eq!(vault.delete("p"), Ok(false));
}

#[test]
fn delete_named_moves_the_active_name() {
    let scratch = Scratch::new();
    let vault = vault(&scratch, &FakeKeychain::default());
    vault.set_named("p", "default", &secret(K1)).unwrap();
    vault.set_named("p", "work", &secret(K2)).unwrap();
    vault.set_active("p", "work").unwrap();
    assert_eq!(vault.delete_named("p", "work"), Ok(true));
    assert_eq!(vault.active("p"), "default");
    assert_eq!(KeyStore::get(&vault, "p").as_deref(), Some(K1));
    assert_eq!(vault.names("p"), ["default"]);
}

#[test]
fn invalid_name_empty_key_and_cap() {
    let scratch = Scratch::new();
    let vault = vault(&scratch, &FakeKeychain::default());
    assert_eq!(vault.set_named("p", "a b", &secret(K1)).unwrap_err(), "invalid key name");
    assert_eq!(vault.set_named("p", "work", &secret("  ")).unwrap_err(), "the key is empty; next: enter the key again, or set it in an environment variable");
    for i in 0..16 {
        vault.set_named("p", &format!("k{i}"), &secret(K1)).unwrap();
    }
    assert_eq!(vault.set_named("p", "k16", &secret(K1)).unwrap_err(), "at most 16 keys per provider");
}

#[test]
fn environment_beats_every_stored_key() {
    let scratch = Scratch::new();
    let vault = vault(&scratch, &FakeKeychain::default());
    vault.set_named("p", "default", &secret(K1)).unwrap();
    vault.set_named("p", "work", &secret(K2)).unwrap();
    vault.set_active("p", "work").unwrap();
    let env = |name: &str| (name == "P_API_KEY").then(|| "from-env".to_string());
    let vars = vec!["P_API_KEY".to_string()];
    let (key, source) = lookup_with("p", &vars, &env, &vault).unwrap();
    assert_eq!((key.expose(), source), ("from-env", KeySource::Env("P_API_KEY".into())));
    let (key, source) = lookup_named_with("p", "default", &vars, &env, &vault).unwrap();
    assert_eq!((key.expose(), source), ("from-env", KeySource::Env("P_API_KEY".into())));
    let (key, source) = lookup_named_with("p", "default", &[], &env, &vault).unwrap();
    assert_eq!((key.expose(), source), (K1, KeySource::Keychain));
}

#[test]
fn legacy_get_and_delete_read_the_old_account() {
    let scratch = Scratch::new();
    let keychain = FakeKeychain::default();
    keychain.set("p", K1).unwrap();
    keychain.set("p:default", K2).unwrap();
    let vault = vault(&scratch, &keychain);
    assert_eq!(vault.legacy_get("p").as_deref(), Some(K1));
    assert_eq!(vault.legacy_delete("p"), Ok(true));
    assert_eq!(vault.legacy_get("p"), None);
    assert_eq!(keychain.accounts(), ["p:default"]);
    assert_eq!(keychain.get("p:default").as_deref(), Some(K2));
}

#[test]
fn unreadable_file_is_never_overwritten() {
    let scratch = Scratch::new();
    let keychain = FakeKeychain { refuse: true, ..Default::default() };
    let vault = vault(&scratch, &keychain);
    std::fs::create_dir_all(scratch.file().parent().unwrap()).unwrap();
    std::fs::write(scratch.file(), "this is not json").unwrap();
    assert!(vault.set_named("p", "work", &secret(K1)).is_err());
    assert_eq!(std::fs::read(scratch.file()).unwrap(), b"this is not json");
}

#[test]
fn debug_output_has_no_key() {
    let scratch = Scratch::new();
    let vault = vault(&scratch, &FakeKeychain::default());
    vault.set_named("p", "default", &secret(K1)).unwrap();
    vault.set_named("p", "work", &secret(K2)).unwrap();
    for key in [K1, K2] {
        assert!(!format!("{vault:?}").contains(key));
        assert!(!format!("{:?}", Secret::new(key)).contains(key));
    }
}
