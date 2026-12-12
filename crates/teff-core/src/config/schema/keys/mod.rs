//! Key rows per area; each file returns its rows (20/03 fills the v0.1 areas, later waves the rest).

use super::Key;

pub mod core;
pub mod general;
pub mod providers;
pub mod judge;
pub mod context;
pub mod plan;
pub mod permissions;
pub mod routing;
pub mod mcp;
pub mod hooks;
pub mod cache;
pub mod memory;
pub mod workflow;
pub mod agents;
pub mod deviation;
pub mod harness;
pub mod waves;
pub mod git;
pub mod repo;
pub mod ci;
pub mod kernel;
pub mod stages;

/// Every area's rows in registry order.
pub fn all_rows() -> Vec<Key> {
    let mut rows = Vec::new();
    rows.extend(core::rows());
    rows.extend(general::rows());
    rows.extend(providers::rows());
    rows.extend(judge::rows());
    rows.extend(context::rows());
    rows.extend(plan::rows());
    rows.extend(permissions::rows());
    rows.extend(routing::rows());
    rows.extend(mcp::rows());
    rows.extend(hooks::rows());
    rows.extend(cache::rows());
    rows.extend(memory::rows());
    rows.extend(workflow::rows());
    rows.extend(agents::rows());
    rows.extend(deviation::rows());
    rows.extend(harness::rows());
    rows.extend(waves::rows());
    rows.extend(git::rows());
    rows.extend(repo::rows());
    rows.extend(ci::rows());
    rows.extend(kernel::rows());
    rows.extend(stages::rows());
    rows
}
