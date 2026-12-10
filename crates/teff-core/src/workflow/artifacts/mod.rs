//! `.bld` specs and ADR drafts written from the plan by the harness (22/02).

mod adr;
mod specs;
pub(crate) mod templates;

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use teff_gate::plan::Plan;

use crate::config::WavesCfg;
use crate::workflow::waves::{CheckOutcome, Wave, WaveHooks};

pub fn hooks(root: &Path, cfg: &WavesCfg) -> Option<Box<dyn WaveHooks>> {
    (cfg.specs != "off").then(|| {
        Box::new(Artifacts {
            root: root.to_path_buf(),
            cfg: cfg.clone(),
            state: Mutex::new(None),
        }) as Box<dyn WaveHooks>
    })
}

struct Artifacts {
    root: PathBuf,
    cfg: WavesCfg,
    state: Mutex<Option<specs::Specs>>,
}

impl WaveHooks for Artifacts {
    fn on_start(&self, plan: &Plan, wave: &Wave) {
        let result = (|| -> io::Result<()> {
            let mut state = self
                .state
                .lock()
                .map_err(|_| io::Error::other("artifact lock poisoned"))?;
            if state.as_ref().is_none_or(|state| state.plan != *plan) {
                *state = Some(specs::Specs::create(&self.root, &self.cfg, plan)?);
            }
            state
                .as_mut()
                .expect("artifact state initialized")
                .start(&self.root, wave)
        })();
        if let Err(error) = result {
            eprintln!("cannot write workflow artifacts: {error}");
        }
    }

    fn on_gate(&self, _plan: &Plan, wave: &Wave, checks: &[CheckOutcome]) {
        let result = (|| -> io::Result<()> {
            let mut state = self
                .state
                .lock()
                .map_err(|_| io::Error::other("artifact lock poisoned"))?;
            if let Some(state) = state.as_mut() {
                state.gate(&self.root, wave, checks)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("cannot update workflow artifacts: {error}");
        }
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn inside(root: &Path, relative: &Path) -> io::Result<PathBuf> {
    if relative.as_os_str().is_empty()
        || relative.to_string_lossy().contains(':')
        || (!cfg!(windows) && relative.to_string_lossy().contains('\\'))
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid(format!(
            "artifact path must be inside the project: {}",
            relative.display()
        )));
    }
    let root = root.canonicalize()?;
    let mut path = root.clone();
    for part in relative.components() {
        path.push(part.as_os_str());
        match path.symlink_metadata() {
            Ok(_) if !path.canonicalize()?.starts_with(&root) => {
                return Err(invalid(format!(
                    "artifact path leaves the project: {}",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

fn write(root: &Path, relative: &Path, text: &str) -> io::Result<()> {
    let path = inside(root, relative)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

fn slug(text: &str) -> String {
    let mut slug = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "plan".into()
    } else {
        slug.chars().take(64).collect()
    }
}

fn next_number(dir: &Path) -> io::Result<u32> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(1),
        Err(error) => return Err(error),
    };
    let mut highest = 0;
    for entry in entries {
        let name = entry?.file_name();
        if let Some((number, _)) = name.to_string_lossy().split_once('-')
            && let Ok(number) = number.parse::<u32>()
        {
            highest = highest.max(number);
        }
    }
    highest
        .checked_add(1)
        .ok_or_else(|| invalid("artifact numbering exhausted"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn windows_backslash_relative_is_accepted_and_parent_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let joined = Path::new(".bld").join("w1").join("spec.md");
        assert!(joined.to_string_lossy().contains('\\'));
        let path = inside(dir.path(), &joined).expect("joined relative path");
        assert!(path.ends_with(Path::new(".bld").join("w1").join("spec.md")));
        assert!(inside(dir.path(), Path::new("..\\x")).is_err());
        assert!(inside(dir.path(), Path::new("C:\\x")).is_err());
    }

    #[test]
    #[cfg(not(windows))]
    fn backslash_relative_is_refused_off_windows() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(inside(dir.path(), Path::new("a\\b")).is_err());
    }
}
