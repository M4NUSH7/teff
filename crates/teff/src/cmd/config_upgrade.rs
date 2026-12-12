//! `teff config upgrade`: moves the removed workflow keys of one file pair to their replacements.

use std::path::{Path, PathBuf};

use teff_core::config::{self, ConfigError, removed};

/// One file of the pair: where it is and what it held, `None` when it does not exist.
struct File {
    path: PathBuf,
    old: Option<String>,
}

impl File {
    fn text(&self) -> &str {
        self.old.as_deref().unwrap_or_default()
    }
}

fn io(op: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> ConfigError {
    let path = path.to_path_buf();
    move |source| ConfigError::Io { op, path, source }
}

/// Reads one file and refuses text that is not TOML, with its line and column.
fn read(path: PathBuf) -> Result<File, ConfigError> {
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io("read", &path)(e)),
    };
    let file = File { path, old };
    let text = file.text();
    if let Err(e) = toml::from_str::<toml::Table>(text) {
        let offset = e.span().map_or(0, |s| s.start).min(text.len());
        let before = &text[..text.floor_char_boundary(offset)];
        return Err(ConfigError::Parse {
            line: before.matches('\n').count() + 1,
            column: before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1,
            message: e.message().trim().to_string(),
            path: file.path,
        });
    }
    Ok(file)
}

/// Copies the old text to `<file>.bak`, then writes the new one.
fn replace(file: &File, new: &str) -> Result<(), ConfigError> {
    if let Some(old) = &file.old {
        let mut name = file.path.clone().into_os_string();
        name.push(".bak");
        let backup = PathBuf::from(name);
        std::fs::write(&backup, old).map_err(io("write", &backup))?;
    }
    std::fs::write(&file.path, new).map_err(io("write", &file.path))
}

// [SOT:cli:config-upgrade] `run` rewrites the removed keys of one workflow.toml and config.toml pair and reports each one.
pub fn run(global: bool, dry_run: bool) -> Result<(), ConfigError> {
    let (home, proj, _library) = config::locate(&super::config::launch_dir()?)?;
    let dir = if global {
        home.root().to_path_buf()
    } else {
        proj.root.join(".teff")
    };
    let workflow = read(dir.join("workflow.toml"))?;
    let settings = read(dir.join("config.toml"))?;
    let out = removed::rewrite(workflow.text(), settings.text()).map_err(|message| {
        ConfigError::Invalid {
            path: dir.clone(),
            message,
        }
    })?;
    if out.moved.is_empty() && out.dropped.is_empty() && out.kept.is_empty() {
        println!("nothing to upgrade");
        return Ok(());
    }
    for m in &out.moved {
        println!("moved {} to {}", m.from, m.to);
    }
    for d in &out.dropped {
        println!("dropped {}: {}", d.key, d.note);
    }
    for k in &out.kept {
        println!("kept {}: {} already has a value", k.from, k.to);
    }
    if dry_run {
        return Ok(());
    }
    // The receiving file goes first so a failed write never loses a value.
    for (file, new) in [(&settings, &out.config), (&workflow, &out.workflow)] {
        if file.text() != new {
            replace(file, new)?;
            println!("wrote {}", file.path.display());
        }
    }
    Ok(())
}
