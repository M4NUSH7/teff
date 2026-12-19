//! `teff config [key] [value] [--project]`.

use std::process::ExitCode;

use teff_core::config::{self, ConfigError, Target};

/// `teff config` subcommands; the positional `teff config <key> <value>` form stays.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum Sub {
    /// Rewrite workflow.json as workflow.toml (version 2)
    Migrate {
        /// Migrate the global file instead of the project's
        #[arg(long)]
        global: bool,
        /// Print the result without writing it
        #[arg(long)]
        dry_run: bool,
    },
    /// Move removed keys of workflow.toml and config.toml to their replacements
    Upgrade {
        /// Upgrade the global files instead of the project's
        #[arg(long)]
        global: bool,
        /// Print what would change without writing it
        #[arg(long)]
        dry_run: bool,
    },
    /// Print every known key with its kind, default and file
    Schema {
        /// Print a Markdown table
        #[arg(long)]
        md: bool,
    },
    /// Print the command table as Markdown (the generated block of docs/commands.md)
    Commands {
        /// Print Markdown (the only format)
        #[arg(long)]
        md: bool,
    },
}

// W18 seam: `config schema` (20/03 fills).
pub fn run(key: Option<&str>, value: Option<&str>, project: bool, origin: bool, sub: Option<Sub>) -> ExitCode {
    let result = match sub {
        Some(Sub::Schema { md }) => return super::config_schema::run(md),
        Some(Sub::Commands { md }) => return super::config_commands::run(md),
        Some(Sub::Migrate { global, dry_run }) => migrate(global, dry_run),
        Some(Sub::Upgrade { global, dry_run }) => super::config_upgrade::run(global, dry_run),
        None => run_inner(key, value, project, origin),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let said = match &e {
                ConfigError::UnknownKey { key, nearest } if nearest.is_empty() => {
                    format!("No setting named {key}.")
                }
                ConfigError::UnknownKey { key, nearest } => {
                    format!("No setting named {key}. Nearest: {}.", nearest.join(", "))
                }
                _ => e.to_string(),
            };
            eprintln!("teff config: {said}");
            ExitCode::FAILURE
        }
    }
}

pub(super) fn launch_dir() -> Result<std::path::PathBuf, ConfigError> {
    std::env::current_dir().map_err(|source| ConfigError::Io {
        op: "read",
        path: ".".into(),
        source,
    })
}

/// `teff config migrate [--global] [--dry-run]`: workflow.json to workflow.toml.
fn migrate(global: bool, dry_run: bool) -> Result<(), ConfigError> {
    let (home, proj, _library) = config::locate(&launch_dir()?)?;
    let dir = if global {
        home.root().to_path_buf()
    } else {
        proj.root.join(".teff")
    };
    let plan = config::migrate::plan(&dir)?;
    for note in &plan.converted.notes {
        eprintln!("note: {note}");
    }
    if dry_run {
        print!("{}", plan.converted.toml);
        return Ok(());
    }
    config::migrate::write(&plan)?;
    println!("wrote {}", plan.toml.display());
    println!("renamed {} to {}", plan.json.display(), plan.backup.display());
    Ok(())
}

fn run_inner(key: Option<&str>, value: Option<&str>, project: bool, origin: bool) -> Result<(), ConfigError> {
    let launch = launch_dir()?;
    let (home, proj, library) = config::locate(&launch)?;
    if let (Some(key), Some(value)) = (key, value) {
        let target = if project {
            Target::Project
        } else {
            Target::Global
        };
        let path = config::set(&home, &proj, key, value, target)?;
        println!("wrote {key} to {}", path.display());
        return Ok(());
    }
    let (settings, sources) = config::load_with_sources(&home, &proj, &library, &launch)?;
    for w in &settings.warnings {
        eprintln!("warning: {w}");
    }
    for note in sources.notes() {
        eprintln!("note: {note}");
    }
    if let config::TrustState::NeedsApproval { summary } = &settings.trust {
        for item in summary {
            eprintln!("  needs approval: {item}");
        }
    }
    let lines = if origin {
        config::show_origin(&settings, &sources, key)?
    } else {
        config::show(&settings, &sources, key)?
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
}
