use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rusqlite::OptionalExtension;
use teff_core::trace::{collect::{collect_connection, only_agent, commit_lineage, open_readonly, resolve_connection, sanitize}, render};
use teff_store::{ProjectRow, StorePaths, TeffHome};

#[derive(Debug, Default)]
pub struct Args {
    pub session: Option<String>,
    pub md: bool,
    pub json: bool,
    pub out: Option<PathBuf>,
    // [SOT:lineage:trace-commit] W16 seam: `teff trace --commit <sha>`; 19/08 reads it
    pub commit: Option<String>,
    // `teff trace --agent <id>`: only that agent's timeline entries
    pub agent: Option<String>,
}

pub fn output(home: &TeffHome, dir: &Path, args: &Args) -> Result<String, String> {
    let current = teff_store::project::discover(dir).map_err(|e| e.to_string())?;
    let library = open_readonly(&home.library().join("index.db")).map_err(|e| e.to_string())?;
    let row = library.query_row(
        "SELECT id, name, path, created_at, last_opened FROM projects WHERE id = ?1", [&current.id],
        |r| Ok(ProjectRow { id: r.get(0)?, name: r.get(1)?, path: PathBuf::from(r.get::<_, String>(2)?), created_at: r.get(3)?, last_opened: r.get(4)? }),
    ).optional().map_err(|e| e.to_string())?.ok_or("project has no recorded sessions")?;
    let state = StorePaths::at(row.path.join(".teff").join("state"));
    let db = open_readonly(&state.memory_db()).map_err(|e| e.to_string())?;
    if let Some(sha) = &args.commit {
        return commit_lineage(&db, sha).map_err(|e| e.to_string());
    }
    let session = resolve_connection(&db, args.session.as_deref()).map_err(|e| e.to_string())?;
    let mut trace = collect_connection(&db, &session, &current.root).map_err(|e| e.to_string())?;
    if let Some(agent) = &args.agent {
        only_agent(&mut trace, agent).map_err(|e| e.to_string())?;
    }
    Ok(if args.json { render::json(&trace) } else if args.md { render::markdown(&trace) } else { render::text(&trace) })
}

fn write_new(path: &Path, body: &str) -> std::io::Result<()> {
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut file = OpenOptions::new().read(true).write(true).open(path)?;
            if file.metadata()?.len() != 0 { return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "output file is not empty")); }
            file.seek(SeekFrom::Start(0))?;
            file
        }
        Err(e) => return Err(e),
    };
    file.write_all(body.as_bytes())
}

pub fn run(args: &Args) -> ExitCode {
    let result = (|| {
        let home = TeffHome::resolve().map_err(|e| e.to_string())?;
        let dir = std::env::current_dir().map_err(|e| e.to_string())?;
        let body = output(&home, &dir, args)?;
        match &args.out {
            Some(path) => write_new(path, &body).map_err(|e| e.to_string())?,
            None => std::io::stdout().lock().write_all(body.as_bytes()).map_err(|e| e.to_string())?,
        }
        Ok::<_, String>(())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let root = std::env::current_dir().unwrap_or_default();
            eprintln!("teff trace: {}", sanitize(&e, &root));
            ExitCode::FAILURE
        }
    }
}
