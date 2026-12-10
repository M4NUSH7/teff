//! The instruction file (plan section 2): global `~/.teff/TEFF.md` and one project file.

use std::path::{Path, PathBuf};

use super::{Result, io};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instructions {
    pub global: Option<Loaded>,
    pub project: Option<Loaded>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub path: PathBuf,
    pub text: String,
}

/// Global: `<home>/TEFF.md`. Project: from `launch` up to `project_root`, the first directory
/// holding `TEFF.md` or `AGENTS.md` wins, `TEFF.md` first. Names match exact-case everywhere.
pub fn find_instructions(
    home_root: &Path,
    launch: &Path,
    project_root: &Path,
) -> Result<Instructions> {
    let global = load_exact(home_root, "TEFF.md")?;
    let mut dir = if launch.starts_with(project_root) {
        launch
    } else {
        project_root
    };
    let project = loop {
        if let Some(found) = load_exact(dir, "TEFF.md")? {
            break Some(found);
        }
        if let Some(found) = load_exact(dir, "AGENTS.md")? {
            break Some(found);
        }
        match dir.parent() {
            Some(parent) if dir != project_root => dir = parent,
            _ => break None,
        }
    };
    Ok(Instructions { global, project })
}

/// The file named exactly `name` in `dir`, compared byte for byte so a case-insensitive file
/// system cannot match `teff.md`.
fn load_exact(dir: &Path, name: &str) -> Result<Option<Loaded>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(None);
    };
    for entry in entries.flatten() {
        if entry.file_name() == name && entry.file_type().is_ok_and(|t| t.is_file()) {
            let path = entry.path();
            let text = std::fs::read_to_string(&path).map_err(io("read", &path))?;
            return Ok(Some(Loaded { path, text }));
        }
    }
    Ok(None)
}
