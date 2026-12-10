use std::sync::Arc;

use crate::commands::Registry;
use crate::engine::EngineBuilder;
use crate::session::Prepared;
use crate::workflow::WorkflowState;

pub mod command;
pub mod kind;
mod policy;
pub mod runner;
pub mod subject;
pub mod branch_kind;
pub mod neverprune;
pub mod branches;
pub mod prune;
pub mod waves;
pub mod worktree;

pub use policy::GitPolicy;
pub use runner::{Git, GitError};

pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let git = Git::open(&p.project.root, &p.project).map(Arc::new);
    if let Some(git) = &git {
        let policy = Arc::new(GitPolicy::new(git.as_ref().clone()));
        if let Some(state) = b.get::<WorkflowState>() {
            state.set_git(policy.clone());
        }
        b.put(policy);
    }
    if let Some(registry) = b.get::<Registry>() {
        registry.register(Arc::new(neverprune::NeverpruneTrue::new(git.clone())));
        registry.register(Arc::new(neverprune::NeverpruneFalse::new(git.clone())));
        registry.register(Arc::new(branches::BranchesCommand::new(git.clone())));
        registry.register(Arc::new(command::GitCommand::new(git)));
    }
}
