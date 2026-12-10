//! Key lookup: the environment, then the OS keychain, then the credentials file; a refused keychain falls back to the file, announced.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Keychain service name; the account is the provider id.
pub const KEYCHAIN_SERVICE: &str = "teff";

/// An API key. `Debug` and `Display` never print it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// `text` with every occurrence of the key replaced, for error bodies that echo it.
    pub fn redact(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.0, "[redacted]")
        }
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// A key as it may be shown: 12 characters or fewer → `…`; otherwise the prefix through the
/// first `-` when that prefix is at most 4 characters (`sk-`), then `…`, then the last 4
/// characters (`sk-…a1b2`).
pub fn mask(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 12 {
        return "…".into();
    }
    let prefix: String = match chars.iter().position(|&c| c == '-') {
        Some(i) if i < 4 => chars[..=i].iter().collect(),
        _ => String::new(),
    };
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}…{tail}")
}

/// Where a key was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Env(String),
    Keychain,
}

/// A credential store keyed by provider id.
pub trait KeyStore {
    fn get(&self, provider: &str) -> Option<String>;
}

/// The OS keychain through `keyring` (service `teff`, account `<provider id>`).
pub struct OsKeychain;

impl KeyStore for OsKeychain {
    fn get(&self, provider: &str) -> Option<String> {
        keyring::Entry::new(KEYCHAIN_SERVICE, provider)
            .ok()?
            .get_password()
            .ok()
    }
}

/// Where a stored key went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    Keychain,
    File(PathBuf),
}

impl Stored {
    /// One line for the user saying where the key went.
    pub fn describe(&self) -> String {
        match self {
            Stored::Keychain => "stored the key in the OS keychain".to_string(),
            Stored::File(path) if cfg!(unix) => format!(
                "stored the key in {} (mode 0600; the OS keychain was not available)",
                path.display()
            ),
            Stored::File(path) => format!(
                "stored the key in {} (in your user profile; the OS keychain was not available)",
                path.display()
            ),
        }
    }
}

/// A credential store teff can write: keychain first, then a file.
pub trait KeyVault: KeyStore {
    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String>;
    /// Removes the key of `provider`; `false` when there was none.
    fn delete(&self, provider: &str) -> Result<bool, String>;
    /// The ids that hold a key in the credentials file (a keychain cannot be listed).
    fn stored_ids(&self) -> Vec<String>;
}

/// The keychain half of [`OsVault`]: the OS one in production, a fake in tests.
pub trait KeychainBackend: Send + Sync {
    fn get(&self, provider: &str) -> Option<String>;
    fn set(&self, provider: &str, key: &str) -> Result<(), String>;
    /// `false` when there was no entry.
    fn delete(&self, provider: &str) -> Result<bool, String>;
}

impl KeychainBackend for OsKeychain {
    fn get(&self, provider: &str) -> Option<String> {
        KeyStore::get(self, provider)
    }

    fn set(&self, provider: &str, key: &str) -> Result<(), String> {
        keyring::Entry::new(KEYCHAIN_SERVICE, provider)
            .and_then(|entry| entry.set_password(key))
            .map_err(|e| format!("keychain: {e}"))
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        match keyring::Entry::new(KEYCHAIN_SERVICE, provider)
            .and_then(|entry| entry.delete_credential())
        {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(format!("keychain: {e}")),
        }
    }
}

/// The OS keychain with a credentials file beside it.
// [SOT:creds:vault] keychain first, announced file fallback, one key per provider id.
pub struct OsVault {
    file: PathBuf,
    keychain: Box<dyn KeychainBackend>,
}

/// Same value as `TEFF_HOME_ENV` in `teff-store/src/home.rs`; this crate does not depend on it.
const TEFF_HOME: &str = "TEFF_HOME";

/// Distinguishes the temp files of two writes in one process.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl OsVault {
    pub fn new(file: PathBuf) -> Self {
        OsVault::with_keychain(file, Box::new(OsKeychain))
    }

    /// A vault over another keychain (tests).
    pub fn with_keychain(file: PathBuf, keychain: Box<dyn KeychainBackend>) -> Self {
        OsVault { file, keychain }
    }

    /// `credentials.json` under `$TEFF_HOME`, else under `<home>/.teff`.
    pub fn default_location() -> Self {
        let root = match std::env::var_os(TEFF_HOME) {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => std::env::home_dir()
                .map(|h| h.join(".teff"))
                .unwrap_or_else(|| PathBuf::from(".teff")),
        };
        OsVault::new(root.join("credentials.json"))
    }

    /// The credentials file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The keys in the file; missing is empty, unreadable or malformed is an error and never overwritten.
    fn read_file(&self) -> Result<BTreeMap<String, String>, String> {
        match std::fs::read_to_string(&self.file) {
            Ok(text) => serde_json::from_str(&text).map_err(|_| {
                format!(
                    "{} is not a JSON object of provider ids and keys; fix or remove it",
                    self.file.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(format!("reading {}: {}", self.file.display(), e.kind())),
        }
    }

    /// Writes `keys` through a temp file and a rename; removes the file when `keys` is empty.
    fn write_file(&self, keys: &BTreeMap<String, String>) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("writing {}: {}", self.file.display(), e.kind());
        if keys.is_empty() {
            return match std::fs::remove_file(&self.file) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(fail(e)),
            };
        }
        let dir = self.file.parent().filter(|d| !d.as_os_str().is_empty());
        if let Some(dir) = dir {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let mut temp = self.file.clone().into_os_string();
        temp.push(format!(".tmp-{}-{}", std::process::id(), TEMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        let temp = PathBuf::from(temp);
        let body = serde_json::to_string_pretty(keys).map_err(|e| format!("encoding the keys: {e}"))?;
        let written = create_private(&temp).and_then(|mut f| {
            f.write_all(body.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()
        });
        let renamed = written.and_then(|()| std::fs::rename(&temp, &self.file));
        if let Err(e) = renamed {
            let _ = std::fs::remove_file(&temp);
            return Err(fail(e));
        }
        Ok(())
    }
}

/// A new file only the owner can read, with no moment of wider access on Unix.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

impl fmt::Debug for OsVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsVault").field("file", &self.file).finish_non_exhaustive()
    }
}

impl KeyStore for OsVault {
    fn get(&self, provider: &str) -> Option<String> {
        self.keychain
            .get(provider)
            .or_else(|| self.read_file().ok()?.remove(provider))
    }
}

impl KeyVault for OsVault {
    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        let key = key.expose().trim();
        if key.is_empty() {
            return Err("the key is empty".to_string());
        }
        let refused = match self.keychain.set(provider, key) {
            Ok(()) => return Ok(Stored::Keychain),
            Err(e) => e,
        };
        let mut keys = self.read_file().map_err(|e| format!("{refused}; {e}"))?;
        keys.insert(provider.to_string(), key.to_string());
        self.write_file(&keys).map_err(|e| format!("{refused}; {e}"))?;
        Ok(Stored::File(self.file.clone()))
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        let keychain = self.keychain.delete(provider);
        let file = self.read_file().and_then(|mut keys| {
            if keys.remove(provider).is_none() {
                return Ok(false);
            }
            self.write_file(&keys).map(|()| true)
        });
        match (keychain, file) {
            (Ok(a), Ok(b)) => Ok(a || b),
            // A file that cannot be read matters only when the keychain had nothing to remove.
            (Ok(true), Err(_)) => Ok(true),
            (Ok(false), Err(e)) | (Err(_), Err(e)) => Err(e),
            // A keychain error is an error only while the key is still in the keychain.
            (Err(e), Ok(_)) if self.keychain.get(provider).is_some() => Err(e),
            (Err(_), Ok(removed)) => Ok(removed),
        }
    }

    fn stored_ids(&self) -> Vec<String> {
        self.read_file().map(|keys| keys.into_keys().collect()).unwrap_or_default()
    }
}

/// Looks up the key for `provider`: each variable in `env_vars` in order, then the keychain.
pub fn lookup(provider: &str, env_vars: &[String]) -> Option<(Secret, KeySource)> {
    lookup_with(
        provider,
        env_vars,
        &|name| std::env::var(name).ok(),
        &OsVault::default_location(),
    )
}

/// [`lookup`] with the environment and the store supplied by the caller.
pub fn lookup_with(
    provider: &str,
    env_vars: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    store: &dyn KeyStore,
) -> Option<(Secret, KeySource)> {
    for name in env_vars {
        if let Some(value) = env(name).filter(|v| !v.trim().is_empty()) {
            return Some((
                Secret(value.trim().to_string()),
                KeySource::Env(name.clone()),
            ));
        }
    }
    store
        .get(provider)
        .filter(|v| !v.trim().is_empty())
        .map(|v| (Secret(v.trim().to_string()), KeySource::Keychain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    struct Fake(HashMap<&'static str, &'static str>);
    impl KeyStore for Fake {
        fn get(&self, provider: &str) -> Option<String> {
            self.0.get(provider).map(|s| s.to_string())
        }
    }

    fn vars(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn environment_beats_keychain() {
        let store = Fake(HashMap::from([("openrouter", "from-keychain")]));
        let env = |name: &str| (name == "OPENROUTER_API_KEY").then(|| "from-env".to_string());
        let (secret, source) =
            lookup_with("openrouter", &vars(&["OPENROUTER_API_KEY"]), &env, &store).unwrap();
        assert_eq!(secret.expose(), "from-env");
        assert_eq!(source, KeySource::Env("OPENROUTER_API_KEY".into()));
    }

    #[test]
    fn keychain_when_environment_is_empty() {
        let store = Fake(HashMap::from([("openrouter", "from-keychain")]));
        let env = |_: &str| Some("  ".to_string());
        let (secret, source) =
            lookup_with("openrouter", &vars(&["OPENROUTER_API_KEY"]), &env, &store).unwrap();
        assert_eq!(secret.expose(), "from-keychain");
        assert_eq!(source, KeySource::Keychain);
    }

    #[test]
    fn later_variable_is_tried() {
        let store = Fake(HashMap::new());
        let env = |name: &str| (name == "GEMINI_API_KEY").then(|| "g".to_string());
        let found = lookup_with(
            "google",
            &vars(&["GOOGLE_API_KEY", "GEMINI_API_KEY"]),
            &env,
            &store,
        );
        assert_eq!(found.unwrap().1, KeySource::Env("GEMINI_API_KEY".into()));
        assert!(lookup_with("none", &[], &|_| None, &store).is_none());
    }

    #[test]
    fn mask_keeps_a_short_prefix_and_the_last_four() {
        assert_eq!(mask("sk-or-v1-0123456789abcdefa1b2"), "sk-…a1b2");
        assert_eq!(mask("abc-0123456789wxyz"), "abc-…wxyz");
        assert_eq!(mask("abcd-0123456789wxyz"), "…wxyz");
        assert_eq!(mask("0123456789abcdef"), "…cdef");
        assert_eq!(mask("sk-123456789"), "…");
        assert_eq!(mask(""), "…");
    }

    /// Touches the real OS keychain under a throwaway account; run with `--ignored`.
    #[test]
    #[ignore = "writes to the OS keychain"]
    fn keychain_round_trip() {
        let vault = OsVault::new(std::env::temp_dir().join("teff-vault-unused.json"));
        let account = format!("teff-probe-test-{}", std::process::id());
        assert_eq!(vault.set(&account, &Secret::new("value-1")), Ok(Stored::Keychain));
        assert_eq!(KeyStore::get(&OsKeychain, &account).as_deref(), Some("value-1"));
        assert_eq!(vault.delete(&account), Ok(true));
        assert_eq!(KeyStore::get(&OsKeychain, &account), None);
        assert_eq!(vault.delete(&account), Ok(false));
    }

    #[test]
    fn stored_describes_where_the_key_went() {
        assert_eq!(Stored::Keychain.describe(), "stored the key in the OS keychain");
        let text = Stored::File(PathBuf::from("c.json")).describe();
        let want = if cfg!(unix) {
            "stored the key in c.json (mode 0600; the OS keychain was not available)"
        } else {
            "stored the key in c.json (in your user profile; the OS keychain was not available)"
        };
        assert_eq!(text, want);
    }

    /// A keychain in memory; `refuse` makes every write fail and `fail_delete` every delete, like a locked or absent keychain.
    #[derive(Clone, Default)]
    struct FakeKeychain {
        keys: Arc<Mutex<HashMap<String, String>>>,
        refuse: bool,
        fail_delete: bool,
    }

    impl KeychainBackend for FakeKeychain {
        fn get(&self, provider: &str) -> Option<String> {
            self.keys.lock().unwrap().get(provider).cloned()
        }

        fn set(&self, provider: &str, key: &str) -> Result<(), String> {
            if self.refuse {
                return Err("keychain: no secret service".into());
            }
            self.keys.lock().unwrap().insert(provider.into(), key.into());
            Ok(())
        }

        fn delete(&self, provider: &str) -> Result<bool, String> {
            if self.fail_delete {
                return Err("keychain: no secret service".into());
            }
            Ok(self.keys.lock().unwrap().remove(provider).is_some())
        }
    }

    /// A folder under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "teff-keys-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        /// A credentials file path in a folder that does not exist yet.
        fn file(&self) -> PathBuf {
            self.0.join("home").join("credentials.json")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn vault(scratch: &Scratch, refuse: bool) -> (OsVault, FakeKeychain) {
        let keychain = FakeKeychain { refuse, ..Default::default() };
        (OsVault::with_keychain(scratch.file(), Box::new(keychain.clone())), keychain)
    }

    const KEY: &str = "sk-test-0123456789abcdef";

    #[test]
    fn a_keychain_success_writes_no_file() {
        let scratch = Scratch::new();
        let (vault, keychain) = vault(&scratch, false);
        assert_eq!(vault.set("openrouter", &Secret::new(KEY)), Ok(Stored::Keychain));
        assert!(!scratch.file().exists());
        assert_eq!(keychain.get("openrouter").as_deref(), Some(KEY));
        assert_eq!(KeyStore::get(&vault, "openrouter").as_deref(), Some(KEY));
    }

    #[test]
    fn a_keychain_refusal_writes_the_file_and_says_so() {
        let scratch = Scratch::new();
        let (vault, keychain) = vault(&scratch, true);
        let stored = vault.set("openrouter", &Secret::new(format!("  {KEY}\n"))).unwrap();
        assert_eq!(stored, Stored::File(scratch.file()));
        assert!(stored.describe().contains(&scratch.file().display().to_string()));
        assert_eq!(keychain.get("openrouter"), None);
        let on_disk: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(scratch.file()).unwrap()).unwrap();
        assert_eq!(on_disk, BTreeMap::from([("openrouter".to_string(), KEY.to_string())]));
        assert_eq!(KeyStore::get(&vault, "openrouter").as_deref(), Some(KEY));
        assert_eq!(vault.stored_ids(), ["openrouter"]);
        let leftovers: Vec<_> = std::fs::read_dir(scratch.file().parent().unwrap()).unwrap().collect();
        assert_eq!(leftovers.len(), 1, "no temp file stays behind");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_and_a_wider_one_is_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new();
        let (vault, _) = vault(&scratch, true);
        vault.set("a", &Secret::new(KEY)).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&scratch.file()), 0o600);
        std::fs::set_permissions(scratch.file(), std::fs::Permissions::from_mode(0o644)).unwrap();
        vault.set("b", &Secret::new(KEY)).unwrap();
        assert_eq!(mode(&scratch.file()), 0o600);
    }

    #[test]
    fn the_keychain_is_read_before_the_file() {
        let scratch = Scratch::new();
        let (file_vault, _) = vault(&scratch, true);
        file_vault.set("p", &Secret::new("from-file-0123456789")).unwrap();
        let (vault, keychain) = vault(&scratch, false);
        assert_eq!(KeyStore::get(&vault, "p").as_deref(), Some("from-file-0123456789"));
        keychain.set("p", "from-keychain-0123456789").unwrap();
        assert_eq!(KeyStore::get(&vault, "p").as_deref(), Some("from-keychain-0123456789"));
    }

    #[test]
    fn delete_removes_both_copies_and_the_empty_file() {
        let scratch = Scratch::new();
        let (file_vault, _) = vault(&scratch, true);
        file_vault.set("a", &Secret::new(KEY)).unwrap();
        file_vault.set("b", &Secret::new(KEY)).unwrap();
        let (vault, keychain) = vault(&scratch, false);
        keychain.set("a", KEY).unwrap();
        assert_eq!(vault.delete("a"), Ok(true));
        assert_eq!(keychain.get("a"), None);
        assert_eq!(vault.stored_ids(), ["b"], "the file copy of a went too");
        assert_eq!(vault.delete("a"), Ok(false));
        assert_eq!(vault.delete("b"), Ok(true));
        assert!(!scratch.file().exists(), "the last key takes the file with it");
        assert_eq!(vault.delete("b"), Ok(false));
    }

    #[test]
    fn delete_is_not_an_error_when_the_file_copy_went_and_the_keychain_is_unreachable() {
        let scratch = Scratch::new();
        let (file_vault, _) = vault(&scratch, true);
        file_vault.set("a", &Secret::new(KEY)).unwrap();
        let keychain = FakeKeychain { fail_delete: true, ..Default::default() };
        let vault = OsVault::with_keychain(scratch.file(), Box::new(keychain.clone()));
        assert_eq!(vault.delete("a"), Ok(true), "the file copy was removed");
        assert!(vault.stored_ids().is_empty());
        assert_eq!(vault.delete("a"), Ok(false), "no keychain service and no file entry: nothing to remove");
        // A key that is still in the keychain after a failed delete is an error.
        keychain.keys.lock().unwrap().insert("k".into(), KEY.into());
        assert!(vault.delete("k").is_err());
    }

    #[test]
    fn a_malformed_file_reads_empty_and_is_never_overwritten() {
        let scratch = Scratch::new();
        std::fs::create_dir_all(scratch.file().parent().unwrap()).unwrap();
        std::fs::write(scratch.file(), "{ not json").unwrap();
        let (vault, _) = vault(&scratch, true);
        assert_eq!(KeyStore::get(&vault, "a"), None);
        assert!(vault.stored_ids().is_empty());
        let err = vault.set("a", &Secret::new(KEY)).unwrap_err();
        assert!(!err.contains(KEY), "{err}");
        assert!(vault.delete("a").unwrap_err().contains("not a JSON object"));
        assert_eq!(std::fs::read_to_string(scratch.file()).unwrap(), "{ not json");
        std::fs::write(scratch.file(), r#"{"a": 5}"#).unwrap();
        assert!(vault.stored_ids().is_empty(), "a value that is not a string is malformed");
    }

    #[test]
    fn an_empty_key_is_refused() {
        let scratch = Scratch::new();
        let (vault, keychain) = vault(&scratch, false);
        assert!(vault.set("a", &Secret::new("  \n")).is_err());
        assert_eq!(keychain.get("a"), None);
        assert!(!scratch.file().exists());
    }

    #[test]
    fn no_message_or_debug_carries_a_key() {
        let scratch = Scratch::new();
        let (vault, _) = vault(&scratch, true);
        let mut seen = vec![format!("{vault:?}")];
        seen.push(vault.set("a", &Secret::new(KEY)).unwrap().describe());
        // A file that cannot be written: its folder is a plain file.
        let blocked = scratch.0.join("blocked");
        std::fs::write(&blocked, "x").unwrap();
        let (vault, _) = {
            let keychain = FakeKeychain { refuse: true, ..Default::default() };
            (OsVault::with_keychain(blocked.join("credentials.json"), Box::new(keychain.clone())), keychain)
        };
        seen.push(vault.set("a", &Secret::new(KEY)).unwrap_err());
        seen.push(format!("{:?}", Stored::File(scratch.file())));
        for text in seen {
            assert!(!text.contains(KEY), "{text}");
        }
    }

    #[test]
    fn lookup_finds_a_file_key_after_the_environment() {
        let scratch = Scratch::new();
        let (vault, _) = vault(&scratch, true);
        vault.set("p", &Secret::new(KEY)).unwrap();
        let none = |_: &str| None;
        let (secret, source) = lookup_with("p", &vars(&["P_API_KEY"]), &none, &vault).unwrap();
        assert_eq!((secret.expose(), source), (KEY, KeySource::Keychain));
        let env = |_: &str| Some("from-env".to_string());
        assert_eq!(lookup_with("p", &vars(&["P_API_KEY"]), &env, &vault).unwrap().0.expose(), "from-env");
    }

    #[test]
    fn secret_never_formats() {
        let s = Secret::new("sk-test-123");
        assert!(!format!("{s:?} {s} {:?}", Some(&s)).contains("sk-test-123"));
        assert_eq!(s.redact("key sk-test-123 bad"), "key [redacted] bad");
    }
}
