mod build;
mod gather;
mod redact;

pub use build::build;
pub use gather::JudgeContextSource;
pub use redact::{drop_outside_root, redact_secrets};

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Tool,
    Approval,
    Gate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentAction {
    pub kind: ActionKind,
    pub text: String,
}

// [SOT:judge:context] Ordered, body-free inputs for the deterministic harness block.
#[derive(Clone, Debug, Default)]
pub struct ContextInputs {
    pub root: PathBuf,
    pub branch: Option<String>,
    pub linked_worktree: bool,
    pub dirty_files: Option<usize>,
    pub phase: Option<String>,
    pub wave: Option<String>,
    pub permission_mode: String,
    pub plan_enforce: bool,
    pub git_policy: String,
    pub write_set: Vec<String>,
    pub recent: Vec<RecentAction>,
    pub decisions: Vec<(String, String)>,
    pub memory: Vec<(String, String)>,
}
