//! `teff worktrees prune`: remove unit worktrees that failed tasks left behind (22/06).

use std::process::ExitCode;

use clap::Subcommand;
use teff_core::git::worktree::{self, UnitVars};
use teff_core::git::Git;
use teff_core::session;

#[derive(Subcommand)]
pub enum WorktreesCommand {
    /// Remove the unit worktrees left by failed tasks
    Prune,
}

pub fn run(cmd: WorktreesCommand) -> ExitCode {
    match cmd {
        WorktreesCommand::Prune => match crate::block_on(prune()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("teff worktrees: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn prune() -> Result<(), String> {
    let launch = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let prepared = session::prepare(&launch).map_err(|e| e.to_string())?;
    let git = Git::open(&prepared.project.root, &prepared.project).ok_or("this folder is not a git project")?;
    let library = prepared.home.library();
    let vars = UnitVars { plan: "", wave: "", unit: "", library: &library, root: &prepared.project.root };
    let dir = worktree::base_dir(&prepared.settings.workflow.git.worktree_dir, &vars).map_err(|e| e.to_string())?;
    let left = worktree::list(&git, &dir).await.map_err(|e| e.to_string())?;
    if left.is_empty() {
        println!("no unit worktrees under {}", dir.display());
        return Ok(());
    }
    let mut failed = 0;
    for wt in &left {
        match worktree::discard(&git, wt).await {
            Ok(()) => println!("removed {} ({})", wt.path.display(), wt.branch),
            Err(e) => {
                failed += 1;
                eprintln!("kept {} ({}): {e}", wt.path.display(), wt.branch);
            }
        }
    }
    if failed == 0 { Ok(()) } else { Err(format!("{failed} of {} worktrees could not be removed", left.len())) }
}
