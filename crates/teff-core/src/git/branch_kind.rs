use std::path::Path;

use crate::config;
use crate::policy::rules_glob;

// [SOT:git:branch-kind] Main takes precedence, then integ, base and unit globs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchKind {
    Main,
    Unit,
    Base,
    Integ,
}

impl BranchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Unit => "unit",
            Self::Base => "base",
            Self::Integ => "integ",
        }
    }
}

/// The glob of a branch template: every `${...}` becomes `*`; `None` when no literal text is left.
pub fn template_glob(template: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let end = rest[start..].find('}')? + start;
        out.push('*');
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out.chars().any(|c| c != '*').then_some(out)
}

fn named(patterns: &[String], template: &str, branch: &str) -> bool {
    patterns.iter().any(|pattern| rules_glob(pattern, branch))
        || template_glob(template).is_some_and(|glob| rules_glob(&glob, branch))
}

// [SOT:git:branch-templates] the wave integration and unit templates count as `kinds.integ` and `kinds.unit` globs
pub fn classify(cfg: &config::Git, branch: &str) -> BranchKind {
    if branch == cfg.base {
        return BranchKind::Main;
    }
    if named(&cfg.kinds.integ, &cfg.integ_branch, branch) {
        return BranchKind::Integ;
    }
    if cfg.kinds.base.iter().any(|pattern| rules_glob(pattern, branch)) {
        return BranchKind::Base;
    }
    // The unit globs and `unit_branch` come last and every other branch is a unit branch, so no further test is needed.
    BranchKind::Unit
}

/// Whether `branch` is named by the unit globs or the `unit_branch` template.
pub fn is_unit_glob(cfg: &config::Git, branch: &str) -> bool {
    named(&cfg.kinds.unit, &cfg.unit_branch, branch)
}

pub fn push_allowed(cfg: &config::Git, kind: BranchKind) -> bool {
    match kind {
        BranchKind::Main => cfg.push_kinds.main,
        BranchKind::Unit => cfg.push_kinds.unit,
        BranchKind::Base => cfg.push_kinds.base,
        BranchKind::Integ => cfg.push_kinds.integ,
    }
}

pub fn head_branch(root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    let dir = if dot_git.is_dir() {
        dot_git
    } else {
        let link = std::fs::read_to_string(dot_git).ok()?;
        root.join(link.trim().strip_prefix("gitdir:")?.trim())
    };
    let head = std::fs::read_to_string(dir.join("HEAD")).ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?;
    if branch.is_empty() {
        None
    } else {
        Some(branch.into())
    }
}
