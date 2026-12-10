//! `teff init`: index and summarise the codebase, leaving vocabulary acceptance to the TUI.

use std::process::ExitCode;
use std::sync::Arc;

use teff_core::index::CodeIndex;
use teff_core::init_model::{self, InitDeps};
use teff_core::models::RoleModels;
use teff_core::session;
use teff_store::Db;

pub fn run() -> ExitCode {
    match run_inner() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff init: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_inner() -> Result<(), String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let prepared = session::prepare(&cwd).map_err(|e| e.to_string())?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| e.to_string())?);
    let index = Arc::new(
        CodeIndex::open(db.clone(), prepared.project.root.clone()).map_err(|e| e.to_string())?,
    );
    let models = Arc::new(
        RoleModels::new(Arc::new(prepared.settings), &prepared.home.cache())
            .map_err(|e| e.to_string())?,
    );
    let deps = InitDeps {
        db,
        root: prepared.project.root,
        project: prepared.project.name,
        index,
        models,
        session: None,
    };
    for line in crate::block_on(init_model::run(&deps)).lines {
        println!("{line}");
    }
    Ok(())
}
