//! `teff init-teff`: set this project up without overwriting anything.

use std::process::ExitCode;

use teff_core::config::{self, TrustState};
use teff_core::project_init;
use teff_core::session;

pub fn run(yes: bool) -> ExitCode {
    match run_inner(yes) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff init-teff: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_inner(yes: bool) -> Result<Vec<String>, String> {
    let launch =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let mut prepared = session::prepare(&launch).map_err(|e| e.to_string())?;
    // Approving the new surface is only the user's call when everything there before was approved.
    let approved_before = !matches!(
        config::trust_state(&prepared.library, &prepared.project),
        Ok(TrustState::NeedsApproval { .. }) | Err(_)
    );
    let plan = project_init::plan(&prepared.project.root, &prepared.project.name, &prepared.settings);
    let mut lines = project_init::apply(&plan)?.lines;
    // [SOT:init:trust] The pin step: only when approved before or with --yes.
    if config::trust_hash(&prepared.project.root).is_some() {
        if approved_before || yes {
            prepared
                .approve_trust()
                .map_err(|e| format!("cannot pin the trust hash: {e}"))?;
            lines.push("pinned the project's .teff/ as approved".into());
        } else {
            lines.push("the project's .teff/ still needs your approval at next start".into());
        }
    }
    Ok(lines)
}
