//! `teff projects list|relink <name> <path>|rm <name>|export <name> [--out <dir>]`.
//!
//! Thin wrappers over `teff_store::Library`. Manages project registration, path relinking,
//! deletion, and consistent export with SQLite VACUUM INTO and FTS integrity checks.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::config::TeffHome;
use teff_store::{Library, project};

#[derive(Subcommand)]
pub enum ProjectsCommand {
    /// List registered projects
    List,
    /// Relink a moved project to a new directory path
    Relink {
        /// Project name or id
        name: String,
        /// New repository/root path
        path: PathBuf,
    },
    /// Remove a project from library index and delete its storage (never touches repository)
    Rm {
        /// Project name or id
        name: String,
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
        ProjectsCommand::Relink { name, path } => run_relink(&library, &name, &path),
        ProjectsCommand::Rm { name } => run_rm(&library, &name),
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
        let exists_str = if p.path.exists() { "yes" } else { "no" };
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

fn run_relink(library: &Library, name_or_id: &str, new_path: &Path) -> ExitCode {
    match library.relink(name_or_id, new_path) {
        Ok(new_row) => {
            println!(
                "relinked project '{}' to {} (id: {})",
                new_row.name,
                new_row.path.display(),
                project::shown(&new_row.id)
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff projects relink: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_rm(library: &Library, name_or_id: &str) -> ExitCode {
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

    let folder = library.folder(&row);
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

    match library.remove(&row.id) {
        Ok(()) => {
            println!(
                "deleted project folder {} and removed '{}' from library index (repository at {} was not touched)",
                folder.display(),
                row.name,
                row.path.display()
            );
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

    let src_dir = library.folder(&row);
    // Exporting onto the source would delete its database; a path that cannot be resolved is refused.
    if src_dir.exists() {
        match (std::fs::canonicalize(&target_dir), std::fs::canonicalize(&src_dir)) {
            (Ok(target), Ok(src)) if target != src => {}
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

    // 1. Export teff.db using VACUUM INTO
    let src_db = teff_store::memory_db(&src_dir);
    let dest_db = teff_store::memory_db(&target_dir);
    if src_db.exists() {
        if dest_db.exists() {
            let _ = std::fs::remove_file(&dest_db);
        }
        let conn = match rusqlite::Connection::open(&src_db) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("teff projects export: failed opening {}: {e}", src_db.display());
                return ExitCode::FAILURE;
            }
        };

        let dest_str = dest_db.to_string_lossy().into_owned();
        if let Err(e) = conn.execute("VACUUM INTO ?1", [&dest_str]) {
            eprintln!("teff projects export: VACUUM INTO failed: {e}");
            return ExitCode::FAILURE;
        }
        drop(conn);

        if let Err(e) = upgrade_copy(&dest_db) {
            eprintln!("teff projects export: failed to upgrade {}: {e}", dest_db.display());
            return ExitCode::FAILURE;
        }

        // Check FTS tables integrity and rebuild if necessary
        if let Ok(exported_conn) = rusqlite::Connection::open(&dest_db) {
            // messages_fts
            let res = exported_conn.execute(
                "INSERT INTO messages_fts(messages_fts) VALUES('integrity-check')",
                [],
            );
            if res.is_err() {
                let _ = exported_conn.execute(
                    "INSERT INTO messages_fts(messages_fts) VALUES('rebuild')",
                    [],
                );
            }

            // prompts_fts
            let res = exported_conn.execute(
                "INSERT INTO prompts_fts(prompts_fts) VALUES('integrity-check')",
                [],
            );
            if res.is_err() {
                let _ = exported_conn.execute(
                    "INSERT INTO prompts_fts(prompts_fts) VALUES('rebuild')",
                    [],
                );
            }
        }
    }

    // 2. Export handoffs/
    let src_handoffs = src_dir.join("handoffs");
    let dest_handoffs = target_dir.join("handoffs");
    if src_handoffs.is_dir() {
        let _ = std::fs::create_dir_all(&dest_handoffs);
        if let Ok(entries) = std::fs::read_dir(&src_handoffs) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let dest = dest_handoffs.join(entry.file_name());
                    let _ = std::fs::copy(&path, &dest);
                }
            }
        }
    }

    // 3. Export .compile-memory-* file if present
    if let Ok(entries) = std::fs::read_dir(&src_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if file_name.starts_with(".compile-memory-") {
                let path = entry.path();
                if path.is_file() {
                    let dest = target_dir.join(&file_name);
                    let _ = std::fs::copy(&path, &dest);
                }
            }
        }
    }

    println!(
        "exported project '{}' ({}) to {}",
        row.name,
        project::shown(&row.id),
        target_dir.display()
    );
    ExitCode::SUCCESS
}

/// Migrates an exported copy to the current table names and removes the old-named backup that migrating it makes.
fn upgrade_copy(db: &Path) -> Result<(), String> {
    let mut name = db.as_os_str().to_owned();
    name.push(".bak");
    let backup = PathBuf::from(name);
    let mut name = backup.as_os_str().to_owned();
    name.push(".keep");
    let keep = PathBuf::from(name);
    // Migrating replaces `.bak`, so one already there is renamed aside and put back.
    let had_backup = backup.exists();
    if had_backup {
        if keep.exists() {
            std::fs::remove_file(&keep).map_err(|e| format!("remove {}: {e}", keep.display()))?;
        }
        std::fs::rename(&backup, &keep).map_err(|e| format!("rename {}: {e}", backup.display()))?;
    }
    let opened = teff_store::Db::open(db).map(drop).map_err(|e| e.to_string());
    let removed = if opened.is_ok() && backup.exists() {
        std::fs::remove_file(&backup).map_err(|e| format!("remove {}: {e}", backup.display()))
    } else {
        Ok(())
    };
    if had_backup {
        std::fs::rename(&keep, &backup).map_err(|e| format!("rename {}: {e}", keep.display()))?;
    }
    opened.and(removed)
}

fn format_timestamp(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    let secs = ms / 1000;
    // Format timestamp simply as seconds or ISO
    format!("{secs}")
}
