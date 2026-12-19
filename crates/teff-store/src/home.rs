//! The global directory `~/.teff/` (plan section 2).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{Result, StoreError, io};
use crate::project::{hex, state_dir};

/// The only environment variable that moves the global directory.
pub const TEFF_HOME_ENV: &str = "TEFF_HOME";

/// The global directory and the fixed paths below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeffHome {
    root: PathBuf,
    user_home: Option<PathBuf>,
}

impl TeffHome {
    /// `$TEFF_HOME` if set and non-empty, else `home_dir()/.teff`.
    pub fn resolve() -> Result<Self> {
        resolve_with(std::env::var_os(TEFF_HOME_ENV), std::env::home_dir())
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            user_home: None,
        }
    }

    /// An explicit root and user home for isolated discovery tests.
    #[doc(hidden)]
    pub fn at_with_user_home(root: impl Into<PathBuf>, user_home: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            user_home: Some(user_home.into()),
        }
    }

    /// A copy that never discovers anything under the user's own home folder.
    pub fn without_user_home(&self) -> Self {
        Self { user_home: None, ..self.clone() }
    }

    pub fn user_home(&self) -> Option<&Path> {
        self.user_home.as_deref()
    }

    /// Creates the root and every folder below it except `models`, which only an old install has. Writes no files. Idempotent.
    pub fn ensure(&self) -> Result<()> {
        for dir in [
            self.root.clone(),
            self.bin(),
            self.skills(),
            self.agents(),
            self.hooks(),
            self.library(),
            self.cache(),
            self.logs(),
        ] {
            std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }
    pub fn models(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn skills(&self) -> PathBuf {
        self.root.join("skills")
    }
    pub fn agents(&self) -> PathBuf {
        self.root.join("agents")
    }
    pub fn hooks(&self) -> PathBuf {
        self.root.join("hooks")
    }
    pub fn library(&self) -> PathBuf {
        self.root.join("library")
    }
    /// Where a folder that gets no store keeps its data: `library/_none-<8 hex of the path hash>/`.
    pub(crate) fn no_store_dir(&self, root: &Path) -> PathBuf {
        self.library().join(format!("_none-{}", hex(&path_hash(root)[..4])))
    }
    /// The store folder of the project at `root`: its state folder when that exists, else its fallback.
    pub fn store_dir(&self, root: &Path) -> PathBuf {
        let state = state_dir(root);
        if state.exists() { state } else { self.no_store_dir(root) }
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn config_toml(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn modellist_toml(&self) -> PathBuf {
        self.root.join("modellist.toml")
    }
    pub fn credentials_json(&self) -> PathBuf {
        self.root.join("credentials.json")
    }
    pub fn workflow_json(&self) -> PathBuf {
        self.root.join("workflow.json")
    }
}

/// The hash that names what belongs to the folder at `root` when the folder itself holds no name.
pub(crate) fn path_hash(root: &Path) -> [u8; 32] {
    Sha256::digest(root.to_string_lossy().as_bytes()).into()
}

fn resolve_with(teff_home: Option<OsString>, home: Option<PathBuf>) -> Result<TeffHome> {
    let root = match teff_home {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.as_ref().map(|h| h.join(".teff")).ok_or(StoreError::NoHome)?,
    };
    Ok(TeffHome { root, user_home: home })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_wins_when_non_empty() {
        let h = resolve_with(Some("/x/t".into()), Some("/home/u".into())).unwrap();
        assert_eq!(h.root(), Path::new("/x/t"));
        assert_eq!(h.user_home(), Some(Path::new("/home/u")));
        let h = resolve_with(Some("/x/t".into()), None).unwrap();
        assert_eq!(h.root(), Path::new("/x/t"));
        assert_eq!(h.user_home(), None);
    }

    #[test]
    fn empty_override_falls_back_to_home() {
        let h = resolve_with(Some("".into()), Some("/home/u".into())).unwrap();
        assert_eq!(h.root(), Path::new("/home/u").join(".teff"));
        assert_eq!(h.user_home(), Some(Path::new("/home/u")));
        let h = resolve_with(None, Some("/home/u".into())).unwrap();
        assert_eq!(h.root(), Path::new("/home/u").join(".teff"));
        assert_eq!(h.user_home(), Some(Path::new("/home/u")));
    }

    #[test]
    fn an_explicit_root_has_no_user_home() {
        assert_eq!(TeffHome::at("/x/t").user_home(), None);
    }

    #[test]
    fn no_home_is_an_error() {
        assert!(matches!(resolve_with(None, None), Err(StoreError::NoHome)));
    }
}
