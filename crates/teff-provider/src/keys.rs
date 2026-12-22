//! Key lookup: the environment, then the OS keychain, then the credentials file; a refused keychain falls back to the file, announced.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Keychain service name of the default home; the account is `<provider>:<name>`.
pub const KEYCHAIN_SERVICE: &str = "teff";

/// The keychain service of one teff home: `teff` for the default one, else `teff-<12 hex of the path hash>`.
pub fn service_for(home: &Path) -> String {
    let home = one_spelling(home);
    if home == one_spelling(&default_home()) {
        return KEYCHAIN_SERVICE.to_string();
    }
    let hash = Sha256::digest(home.to_string_lossy().as_bytes());
    let short: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("{KEYCHAIN_SERVICE}-{short}")
}

/// `path` made absolute with no trailing separator, and in lower case on Windows, so one folder keeps one service name.
fn one_spelling(path: &Path) -> PathBuf {
    let whole: PathBuf = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()).components().collect();
    if cfg!(windows) { PathBuf::from(whole.to_string_lossy().to_lowercase()) } else { whole }
}

/// `.teff` in the user home.
fn default_home() -> PathBuf {
    std::env::home_dir().map(|h| h.join(".teff")).unwrap_or_else(|| PathBuf::from(".teff"))
}

/// `$TEFF_HOME` if set and non-empty, else the default home.
fn home_in_force() -> PathBuf {
    match std::env::var_os(TEFF_HOME) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => default_home(),
    }
}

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

/// The name of the first key stored for a provider.
pub const DEFAULT_KEY: &str = "default";

// [SOT:creds:named] A key name is 1 to 32 characters of letters, digits, `_` and `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The keychain account and credentials-file key of one named key: `<provider>:<name>`.
pub fn account(provider: &str, name: &str) -> String {
    format!("{provider}:{name}")
}

/// The 8 hex characters of the SHA-256 of a key: the only form of a key a screen may show.
pub fn tag(key: &Secret) -> String {
    let mut hash = Sha256::new();
    hash.update(key.expose().as_bytes());
    hash.finalize().iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// Where a key was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Env(String),
    Keychain,
}

/// A credential store keyed by provider id.
pub trait KeyStore {
    /// The active key of `provider`.
    fn get(&self, provider: &str) -> Option<String>;

    /// The key of `provider` stored under `name`; a store without names has only the default one.
    fn get_named(&self, provider: &str, name: &str) -> Option<String> {
        if name == DEFAULT_KEY { self.get(provider) } else { None }
    }
}

/// The OS keychain through `keyring` (the service of the home in force); `get` takes the account as it is.
pub struct OsKeychain;

impl KeyStore for OsKeychain {
    fn get(&self, provider: &str) -> Option<String> {
        keyring::Entry::new(&service_for(&home_in_force()), provider)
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

/// What a store without named keys answers for any other name.
const NO_NAMES: &str = "named keys are not supported by this store";

/// A credential store teff can write: keychain first, then a file.
pub trait KeyVault: KeyStore {
    /// Writes the active key of `provider`.
    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String>;
    /// Removes every key of `provider`; `false` when there was none.
    fn delete(&self, provider: &str) -> Result<bool, String>;
    /// The ids that hold a key in the credentials file (a keychain cannot be listed).
    fn stored_ids(&self) -> Vec<String>;

    fn set_named(&self, provider: &str, name: &str, key: &Secret) -> Result<Stored, String> {
        if name == DEFAULT_KEY { self.set(provider, key) } else { Err(NO_NAMES.to_string()) }
    }

    /// Removes one named key; `false` when there was none.
    fn delete_named(&self, provider: &str, name: &str) -> Result<bool, String> {
        if name == DEFAULT_KEY { self.delete(provider) } else { Err(NO_NAMES.to_string()) }
    }

    /// The key names of `provider` in insertion order.
    fn names(&self, provider: &str) -> Vec<String> {
        self.get(provider).map(|_| DEFAULT_KEY.to_string()).into_iter().collect()
    }

    /// The name of the active key of `provider`.
    fn active(&self, _provider: &str) -> String {
        DEFAULT_KEY.to_string()
    }

    fn set_active(&self, _provider: &str, name: &str) -> Result<(), String> {
        if name == DEFAULT_KEY { Ok(()) } else { Err(NO_NAMES.to_string()) }
    }
}

/// The keychain half of [`OsVault`]: the OS one in production, a fake in tests.
pub trait KeychainBackend: Send + Sync {
    fn get(&self, account: &str) -> Option<String>;
    fn set(&self, account: &str, key: &str) -> Result<(), String>;
    /// `false` when there was no entry.
    fn delete(&self, account: &str) -> Result<bool, String>;
}

impl KeychainBackend for OsKeychain {
    fn get(&self, account: &str) -> Option<String> {
        KeyStore::get(self, account)
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        keyring::Entry::new(&service_for(&home_in_force()), account)
            .and_then(|entry| entry.set_password(key))
            .map_err(|e| format!("keychain: {e}"))
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        match keyring::Entry::new(&service_for(&home_in_force()), account)
            .and_then(|entry| entry.delete_credential())
        {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(format!("keychain: {e}")),
        }
    }
}

/// The OS keychain with a credentials file beside it.
// [SOT:creds:vault] keychain first, announced file fallback, named keys per provider id.
pub struct OsVault {
    file: PathBuf,
    keychain: Box<dyn KeychainBackend>,
}

/// Same value as `TEFF_HOME_ENV` in `teff-store/src/home.rs`; this crate does not depend on it.
const TEFF_HOME: &str = "TEFF_HOME";

/// Distinguishes the temp files of two writes in one process.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The most names one provider holds.
const MAX_KEYS: usize = 16;

/// One provider in `key-names.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ProviderNames {
    active: String,
    names: Vec<String>,
}

/// `key-names.json`: provider id to its key names.
type Index = BTreeMap<String, ProviderNames>;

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
        OsVault::new(home_in_force().join("credentials.json"))
    }

    /// The credentials file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    // [SOT:creds:index] `key-names.json` beside the credentials file: names and the active name, no key.
    pub fn names_file(&self) -> PathBuf {
        self.file.with_file_name("key-names.json")
    }

    /// The index; missing is empty, unreadable or malformed is an error and never overwritten.
    fn read_index(&self) -> Result<Index, String> {
        let path = self.names_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|_| format!("{} is not a list of key names; fix or remove it", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Index::new()),
            Err(e) => Err(format!("reading {}: {}", path.display(), e.kind())),
        }
    }

    /// Writes the index through a temp file and a rename; removes the file when it is empty.
    fn write_index(&self, index: &Index) -> Result<(), String> {
        let path = self.names_file();
        let fail = |e: std::io::Error| format!("writing {}: {}", path.display(), e.kind());
        if index.is_empty() {
            return match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(fail(e)),
            };
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let body = serde_json::to_string_pretty(index).map_err(|e| format!("encoding the key names: {e}"))?;
        let temp = path.with_extension(format!("tmp-{}-{}", std::process::id(), TEMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        let written = std::fs::write(&temp, format!("{body}\n")).and_then(|()| std::fs::rename(&temp, &path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(fail(e));
        }
        Ok(())
    }

    /// Drops the names of `provider` that are `gone` from the index; `true` when one was listed.
    fn unlist(&self, mut index: Index, provider: &str, gone: impl Fn(&str) -> bool) -> Result<bool, String> {
        let Some(mut listed) = index.remove(provider) else {
            return Ok(false);
        };
        let before = listed.names.len();
        listed.names.retain(|n| !gone(n));
        if listed.names.len() == before {
            return Ok(false);
        }
        if let Some(first) = listed.names.first() {
            if !listed.names.contains(&listed.active) {
                listed.active = first.clone();
            }
            index.insert(provider.to_string(), listed);
        }
        self.write_index(&index).map(|()| true)
    }

    // [SOT:creds:legacy] Reads the pre-named account `<provider>` in the keychain and the file.
    pub fn legacy_get(&self, provider: &str) -> Option<String> {
        self.read_account(provider)
    }

    /// Removes the pre-named account `<provider>`; `false` when there was none.
    pub fn legacy_delete(&self, provider: &str) -> Result<bool, String> {
        self.remove_account(provider)
    }

    /// The key of one account: the keychain, then the file.
    fn read_account(&self, account: &str) -> Option<String> {
        self.keychain.get(account).or_else(|| self.read_file().ok()?.remove(account))
    }

    /// Stores `key` under one account: the keychain, else the file.
    fn write_account(&self, account: &str, key: &str) -> Result<Stored, String> {
        let refused = match self.keychain.set(account, key) {
            Ok(()) => return Ok(Stored::Keychain),
            Err(e) => e,
        };
        let mut keys = self.read_file().map_err(|e| format!("{refused}; {e}"))?;
        keys.insert(account.to_string(), key.to_string());
        self.write_file(&keys).map_err(|e| format!("{refused}; {e}"))?;
        Ok(Stored::File(self.file.clone()))
    }

    /// Removes one account from the keychain and the file; `false` when neither had it.
    fn remove_account(&self, account: &str) -> Result<bool, String> {
        let keychain = self.keychain.delete(account);
        let file = self.read_file().and_then(|mut keys| {
            if keys.remove(account).is_none() {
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
            (Err(e), Ok(_)) if self.keychain.get(account).is_some() => Err(e),
            (Err(_), Ok(removed)) => Ok(removed),
        }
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
        // A damaged index gives no key: falling back to `default` could use another account's key.
        let listed = self.read_index().ok()?.remove(provider);
        self.get_named(provider, &listed.map_or_else(|| DEFAULT_KEY.to_string(), |l| l.active))
    }

    fn get_named(&self, provider: &str, name: &str) -> Option<String> {
        self.read_account(&account(provider, name))
    }
}

impl KeyVault for OsVault {
    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        self.set_named(provider, &self.active(provider), key)
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        let index = self.read_index();
        let mut names = BTreeSet::from([DEFAULT_KEY.to_string()]);
        if let Some(listed) = index.as_ref().ok().and_then(|i| i.get(provider)) {
            names.extend(listed.names.iter().cloned());
        }
        if let Ok(keys) = self.read_file() {
            let prefix = account(provider, "");
            names.extend(keys.keys().filter_map(|k| k.strip_prefix(&prefix)).map(str::to_string));
        }
        let (mut removed, mut failed, mut kept) = (false, None, BTreeSet::new());
        for name in names {
            match self.remove_account(&account(provider, &name)) {
                Ok(gone) => removed |= gone,
                Err(e) => {
                    failed = Some(e);
                    kept.insert(name);
                }
            }
        }
        // The pre-named key goes too, or a later migration would bring it back.
        match self.legacy_delete(provider) {
            Ok(gone) => removed |= gone,
            Err(e) => failed = Some(e),
        }
        // A name whose key could not be removed stays listed, so it can be removed later.
        let unlisted = index.and_then(|i| self.unlist(i, provider, |n| !kept.contains(n)));
        match failed {
            Some(e) => Err(e),
            None => Ok(unlisted? || removed),
        }
    }

    fn stored_ids(&self) -> Vec<String> {
        let Ok(keys) = self.read_file() else {
            return Vec::new();
        };
        let ids: BTreeSet<String> = keys
            .into_keys()
            .map(|k| k.split_once(':').map(|(id, _)| id.to_string()).unwrap_or(k))
            .collect();
        ids.into_iter().collect()
    }

    fn set_named(&self, provider: &str, name: &str, key: &Secret) -> Result<Stored, String> {
        if !valid_name(name) {
            return Err("invalid key name".to_string());
        }
        let key = key.expose().trim();
        if key.is_empty() {
            return Err("the key is empty; next: enter the key again, or set it in an environment variable".to_string());
        }
        let mut index = self.read_index()?;
        // An unindexed `default` key counts as listed, so a new name is added beside it.
        if !index.contains_key(provider) && self.get_named(provider, DEFAULT_KEY).is_some() {
            index.insert(
                provider.to_string(),
                ProviderNames { active: DEFAULT_KEY.to_string(), names: vec![DEFAULT_KEY.to_string()] },
            );
        }
        let listed = index
            .entry(provider.to_string())
            .or_insert_with(|| ProviderNames { active: DEFAULT_KEY.to_string(), names: Vec::new() });
        // The first key of a provider is the default one, whatever name was asked for.
        let name = if listed.names.is_empty() { DEFAULT_KEY } else { name };
        let new = !listed.names.iter().any(|n| n == name);
        if new && listed.names.len() >= MAX_KEYS {
            return Err(format!("at most {MAX_KEYS} keys per provider"));
        }
        let stored = self.write_account(&account(provider, name), key)?;
        if new {
            if listed.names.is_empty() {
                listed.active = name.to_string();
            }
            listed.names.push(name.to_string());
            if let Err(e) = self.write_index(&index) {
                let _ = self.remove_account(&account(provider, name));
                return Err(e);
            }
        }
        Ok(stored)
    }

    fn delete_named(&self, provider: &str, name: &str) -> Result<bool, String> {
        let index = self.read_index()?;
        let removed = self.remove_account(&account(provider, name))?;
        let listed = self.unlist(index, provider, |n| n == name)?;
        Ok(removed || listed)
    }

    fn names(&self, provider: &str) -> Vec<String> {
        let listed = self.read_index().ok().and_then(|mut i| i.remove(provider));
        match listed {
            Some(l) => l.names,
            None if self.get_named(provider, DEFAULT_KEY).is_some() => vec![DEFAULT_KEY.to_string()],
            None => Vec::new(),
        }
    }

    fn active(&self, provider: &str) -> String {
        let listed = self.read_index().ok().and_then(|mut i| i.remove(provider));
        listed.map_or_else(|| DEFAULT_KEY.to_string(), |l| l.active)
    }

    fn set_active(&self, provider: &str, name: &str) -> Result<(), String> {
        let mut index = self.read_index()?;
        let listed = index
            .get_mut(provider)
            .filter(|l| l.names.iter().any(|n| n == name))
            .ok_or_else(|| format!("no key named {name}"))?;
        listed.active = name.to_string();
        self.write_index(&index)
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
    env_or_stored(env_vars, env, || store.get(provider))
}

/// [`lookup_with`] for the key stored under `name`.
pub fn lookup_named_with(
    provider: &str,
    name: &str,
    env_vars: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    store: &dyn KeyStore,
) -> Option<(Secret, KeySource)> {
    env_or_stored(env_vars, env, || store.get_named(provider, name))
}

/// The first variable of `env_vars` with a value, else what the store holds.
fn env_or_stored(
    env_vars: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    stored: impl FnOnce() -> Option<String>,
) -> Option<(Secret, KeySource)> {
    for name in env_vars {
        if let Some(value) = env(name).filter(|v| !v.trim().is_empty()) {
            return Some((
                Secret(value.trim().to_string()),
                KeySource::Env(name.clone()),
            ));
        }
    }
    stored()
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
        let scratch = Scratch::new();
        let vault = OsVault::new(scratch.file());
        let id = format!("teff-probe-test-{}", std::process::id());
        let entry = account(&id, DEFAULT_KEY);
        assert_eq!(vault.set(&id, &Secret::new("value-1")), Ok(Stored::Keychain));
        assert_eq!(KeyStore::get(&OsKeychain, &entry).as_deref(), Some("value-1"));
        assert_eq!(vault.delete(&id), Ok(true));
        assert_eq!(KeyStore::get(&OsKeychain, &entry), None);
        assert_eq!(vault.delete(&id), Ok(false));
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
        assert_eq!(keychain.get("openrouter:default").as_deref(), Some(KEY));
        assert_eq!(KeyStore::get(&vault, "openrouter").as_deref(), Some(KEY));
    }

    #[test]
    fn unindexed_default_is_listed_and_kept() {
        let scratch = Scratch::new();
        let (vault, keychain) = vault(&scratch, false);
        keychain.set("p:default", KEY).unwrap();
        assert!(!vault.names_file().exists());
        assert_eq!(vault.names("p"), ["default"]);
        vault.set_named("p", "work", &Secret::new("sk-work-0123456789abcdef")).unwrap();
        assert_eq!(vault.get_named("p", "default").as_deref(), Some(KEY));
        assert_eq!(vault.get_named("p", "work").as_deref(), Some("sk-work-0123456789abcdef"));
        assert_eq!(vault.names("p"), ["default", "work"]);
        assert_eq!(vault.active("p"), "default");
    }

    #[test]
    fn a_keychain_refusal_writes_the_file_and_says_so() {
        let scratch = Scratch::new();
        let (vault, keychain) = vault(&scratch, true);
        let stored = vault.set("openrouter", &Secret::new(format!("  {KEY}\n"))).unwrap();
        assert_eq!(stored, Stored::File(scratch.file()));
        assert!(stored.describe().contains(&scratch.file().display().to_string()));
        assert_eq!(keychain.get("openrouter:default"), None);
        let on_disk: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(scratch.file()).unwrap()).unwrap();
        assert_eq!(on_disk, BTreeMap::from([("openrouter:default".to_string(), KEY.to_string())]));
        assert_eq!(KeyStore::get(&vault, "openrouter").as_deref(), Some(KEY));
        assert_eq!(vault.stored_ids(), ["openrouter"]);
        let leftovers: Vec<_> = std::fs::read_dir(scratch.file().parent().unwrap()).unwrap().collect();
        assert_eq!(leftovers.len(), 2, "the keys and their names, no temp file");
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
        keychain.set("p:default", "from-keychain-0123456789").unwrap();
        assert_eq!(KeyStore::get(&vault, "p").as_deref(), Some("from-keychain-0123456789"));
    }

    #[test]
    fn delete_removes_both_copies_and_the_empty_file() {
        let scratch = Scratch::new();
        let (file_vault, _) = vault(&scratch, true);
        file_vault.set("a", &Secret::new(KEY)).unwrap();
        file_vault.set("b", &Secret::new(KEY)).unwrap();
        let (vault, keychain) = vault(&scratch, false);
        keychain.set("a:default", KEY).unwrap();
        assert_eq!(vault.delete("a"), Ok(true));
        assert_eq!(keychain.get("a:default"), None);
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
        keychain.keys.lock().unwrap().insert("k:default".into(), KEY.into());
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
        assert_eq!(keychain.get("a:default"), None);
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
    fn delete_takes_the_pre_named_key_and_every_file_name() {
        let scratch = Scratch::new();
        std::fs::create_dir_all(scratch.file().parent().unwrap()).unwrap();
        std::fs::write(scratch.file(), r#"{"p": "old", "p:lost": "unlisted", "q": "old", "q:default": "new"}"#).unwrap();
        let (vault, keychain) = vault(&scratch, false);
        keychain.set("p", KEY).unwrap();
        assert_eq!(vault.stored_ids(), ["p", "q"], "each id once");
        assert_eq!(vault.delete("p"), Ok(true));
        assert_eq!(keychain.get("p"), None);
        assert_eq!(vault.stored_ids(), ["q"]);
    }

    #[test]
    fn a_key_that_cannot_be_removed_stays_listed() {
        let scratch = Scratch::new();
        let keychain = FakeKeychain { fail_delete: true, ..Default::default() };
        let vault = OsVault::with_keychain(scratch.file(), Box::new(keychain.clone()));
        vault.set("p", &Secret::new(KEY)).unwrap();
        assert!(vault.delete("p").is_err());
        assert_eq!(vault.names("p"), ["default"]);
    }

    #[test]
    fn secret_never_formats() {
        let s = Secret::new("sk-test-123");
        assert!(!format!("{s:?} {s} {:?}", Some(&s)).contains("sk-test-123"));
        assert_eq!(s.redact("key sk-test-123 bad"), "key [redacted] bad");
    }
}
