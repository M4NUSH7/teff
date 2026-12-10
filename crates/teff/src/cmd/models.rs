//! `teff models prune`: removes the local model files left from before 0.2.0.
//!
//! The local model runtime is gone. `list`, `pull` and `rm` only print that; `prune` lists
//! `models/laya*` under the teff home with sizes and deletes exactly those entries after a yes
//! or `--yes`. Nothing else under the home is touched.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::config::TeffHome;

use crate::cmd::doctor::{format_bytes, model_leftovers};

#[derive(Subcommand)]
pub enum ModelsCommand {
    /// Removed: there is no local model to list
    List,
    /// Removed: there is no local model to pull
    Pull {
        /// Ignored
        name: Option<String>,
    },
    /// Removed: there is no local model to remove
    Rm {
        /// Ignored
        name: Option<String>,
    },
    /// List the old local model files with their sizes and delete them after a yes
    Prune {
        /// Delete without asking
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(cmd: ModelsCommand) -> ExitCode {
    let verb = match cmd {
        ModelsCommand::List => "list",
        ModelsCommand::Pull { .. } => "pull",
        ModelsCommand::Rm { .. } => "rm",
        ModelsCommand::Prune { yes } => return run_prune(yes),
    };
    eprintln!("teff models {verb}: removed, teff has no local model; 'teff models prune' deletes old model files");
    ExitCode::FAILURE
}

fn run_prune(yes: bool) -> ExitCode {
    let home = match TeffHome::resolve() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("teff models prune: {e}");
            return ExitCode::FAILURE;
        }
    };
    let stdin = std::io::stdin();
    prune(&home.models(), yes, &mut stdin.lock(), &mut std::io::stdout())
}

/// Lists the `laya*` entries of `models_dir` and removes them after a yes (or when `yes`).
fn prune(models_dir: &Path, yes: bool, input: &mut dyn BufRead, out: &mut dyn Write) -> ExitCode {
    let found = model_leftovers(models_dir);
    if found.is_empty() {
        let _ = writeln!(out, "no local model files in {}", models_dir.display());
        return ExitCode::SUCCESS;
    }
    let total: u64 = found.iter().map(|(_, size)| size).sum();
    for (path, size) in &found {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let _ = writeln!(out, "{:<40} {}", name, format_bytes(*size));
    }
    let _ = writeln!(out, "{} entries, {} in {}", found.len(), format_bytes(total), models_dir.display());

    if !yes {
        let _ = write!(out, "delete these? [y/N] ");
        let _ = out.flush();
        let mut line = String::new();
        let said_yes = input.read_line(&mut line).is_ok()
            && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        if !said_yes {
            let _ = writeln!(out, "cancelled");
            return ExitCode::SUCCESS;
        }
    }

    let mut failed = false;
    for (path, _) in &found {
        match remove_entry(path) {
            Ok(()) => {
                let _ = writeln!(out, "removed {}", path.display());
            }
            Err(e) => {
                eprintln!("teff models prune: {}: {e}", path.display());
                failed = true;
            }
        }
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// Removes one entry. A symbolic link is removed itself, never followed.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    }
}
