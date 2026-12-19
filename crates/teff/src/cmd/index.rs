//! `teff index`: rebuild the project's code index from the shell.

use std::process::ExitCode;
use std::sync::Arc;

use teff_core::index::CodeIndex;
use teff_core::session;
use teff_store::Db;

/// Failed files listed before the rest are counted.
const SHOWN: usize = 20;

pub fn run() -> ExitCode {
    match run_inner() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff index: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_inner() -> Result<(), String> {
    let launch =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let prepared = session::prepare(&launch).map_err(|e| e.to_string())?;
    let db = teff_core::index::open_code(&prepared.paths).map_err(|e| e.to_string())?.db;
    let index =
        CodeIndex::open(db.clone(), prepared.project.root.clone()).map_err(|e| e.to_string())?;
    let memory = Db::open(&prepared.paths.memory_db()).map_err(|e| e.to_string())?;
    index.set_error_log(Arc::new(memory));
    let report = index.rebuild().map_err(|e| e.to_string())?;
    println!(
        "indexed {} files, {} symbols, {} edges in {:.1} s",
        report.files_indexed,
        report.symbols,
        report.edges,
        report.ms as f64 / 1000.0
    );
    if report.files_failed > 0 {
        let failed = failed_files(&db).map_err(|e| e.to_string())?;
        for (path, error) in failed.iter().take(SHOWN) {
            println!("failed  {path}  {error}");
        }
        if failed.len() > SHOWN {
            println!("… {} more", failed.len() - SHOWN);
        }
    }
    Ok(())
}

/// Files the index could not read or parse, with the first line of the error.
fn failed_files(db: &Db) -> teff_store::Result<Vec<(String, String)>> {
    db.read(|c| {
        let mut stmt =
            c.prepare("SELECT path, error FROM index_files WHERE error IS NOT NULL ORDER BY path")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .map(|(path, error)| (path, error.lines().next().unwrap_or("").to_string()))
            .collect())
    })
}
