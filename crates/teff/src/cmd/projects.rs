//! `teff projects list|rm <name> [--data]|export <name> [--out <dir>]`.
//!
//! Thin wrappers over `teff_store::Library` and the shared session store helpers.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::config::TeffHome;
use teff_core::session::{export_store, remove_project};
use teff_store::{Library, project};

#[derive(Subcommand)]
pub enum ProjectsCommand {
    /// List registered projects
    List,
    /// Remove a project from the library index (never touches the repository)
    Rm {
        /// Project name or id
        name: String,
        /// Also delete the project's .teff/state folder
        #[arg(long)]
        data: bool,
    },
    /// Export a project database and handoffs to an output folder
    Export {
        /// Project name or id
        name: String,
        /// Output directory (defaults to current directory)
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

pub fn run(cmd: ProjectsCommand) -> ExitCode {
    let home = match TeffHome::resolve() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("teff projects: {e}");
            return ExitCode::FAILURE;
        }
    };

    let library = match Library::open(&home) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("teff projects: failed to open library: {e}");
            return ExitCode::FAILURE;
        }
    };

    match cmd {
        ProjectsCommand::List => run_list(&library),
        ProjectsCommand::Rm { name, data } => run_rm(&library, &name, data),
        ProjectsCommand::Export { name, out } => run_export(&library, &name, out.as_deref()),
    }
}

fn run_list(library: &Library) -> ExitCode {
    let projects = match library.list() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("teff projects list: {e}");
            return ExitCode::FAILURE;
        }
    };

    if projects.is_empty() {
        println!("No projects registered.");
        return ExitCode::SUCCESS;
    }

    println!(
        "{:<20} {:<13} {:<24} {:<8} PATH",
        "NAME", "ID", "LAST OPENED", "EXISTS"
    );

    for p in projects {
        let exists_str = if p.path.exists() { "yes" } else { "missing" };
        let dt = format_timestamp(p.last_opened);
        println!(
            "{:<20} {:<13} {:<24} {:<8} {}",
            p.name,
            project::shown(&p.id),
            dt,
            exists_str,
            p.path.display()
        );
    }

    ExitCode::SUCCESS
}

fn run_rm(library: &Library, name_or_id: &str, data: bool) -> ExitCode {
    let row = match library.get(name_or_id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            eprintln!("teff projects rm: project '{name_or_id}' not found");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("teff projects rm: {e}");
            return ExitCode::FAILURE;
        }
    };

    print!("delete project '{}' ({})? [y/N] ", row.name, project::shown(&row.id));
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err()
        || (!line.trim().eq_ignore_ascii_case("y")
            && !line.trim().eq_ignore_ascii_case("yes"))
    {
        println!("cancelled");
        return ExitCode::SUCCESS;
    }

    let state = row.path.join(".teff").join("state");
    match remove_project(library, &row.id, data) {
        Ok(()) => {
            if data {
                println!(
                    "deleted project state {} and removed '{}' ({}) from library index (repository at {} was not touched)",
                    state.display(),
                    row.name,
                    project::shown(&row.id),
                    row.path.display()
                );
            } else {
                println!(
                    "removed '{}' ({}) from library index; kept {} (pass --data to delete it); repository at {} was not touched",
                    row.name,
                    project::shown(&row.id),
                    state.display(),
                    row.path.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff projects rm: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_export(library: &Library, name_or_id: &str, out: Option<&Path>) -> ExitCode {
    let row = match library.get(name_or_id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            eprintln!("teff projects export: project '{name_or_id}' not found");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("teff projects export: {e}");
            return ExitCode::FAILURE;
        }
    };

    let base_out = out.unwrap_or_else(|| Path::new("."));
    let target_dir = base_out.join(row.folder_name());
    if let Err(e) = std::fs::create_dir_all(&target_dir) {
        eprintln!(
            "teff projects export: failed to create target directory {}: {e}",
            target_dir.display()
        );
        return ExitCode::FAILURE;
    }

    let src = teff_store::StorePaths::at(row.path.join(".teff").join("state"));
    // Exporting onto the source would delete its database; a path that cannot be resolved is refused.
    if src.state().exists() {
        match (std::fs::canonicalize(&target_dir), std::fs::canonicalize(src.state())) {
            (Ok(target), Ok(source)) if target != source => {}
            (Ok(_), Ok(_)) => {
                eprintln!(
                    "teff projects export: the output folder is the project's own folder; choose another --out"
                );
                return ExitCode::FAILURE;
            }
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("teff projects export: failed to resolve the output folder: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Err(e) = export_store(&src, &target_dir) {
        eprintln!("teff projects export: {e}");
        return ExitCode::FAILURE;
    }

    println!(
        "exported project '{}' ({}) to {}",
        row.name,
        project::shown(&row.id),
        target_dir.display()
    );
    ExitCode::SUCCESS
}

fn format_timestamp(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    let secs = ms / 1000;
    // Format timestamp simply as seconds or ISO
    format!("{secs}")
}
