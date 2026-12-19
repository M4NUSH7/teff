//! A migration's version is its position in the list, not its file number. New migrations
//! are appended; earlier entries and SQL files are never edited. `0005_gate.sql` is version 7
//! because `0010_mcp.sql` and `0012_cache_miss.sql` shipped first.

use rusqlite_migration::{M, Migrations};

/// A project's `memory.teffdb`.
const PROJECT: &[M<'static>] = &[
    M::up(include_str!("0001_core.sql")),
    M::up(include_str!("0003_turns.sql")),
    M::up(include_str!("0004_sot.sql")),
    M::up(include_str!("0010_mcp.sql")),
    M::up(include_str!("0012_cache_miss.sql")),
    M::up(include_str!("0005_gate.sql")),
    M::up(include_str!("0008_memory.sql")),
    M::up(include_str!("0011_context.sql")),
    M::up(include_str!("0006_routing.sql")),
    M::up(include_str!("0013_usage_detail.sql")),
    M::up(include_str!("0007_subagents.sql")),
    M::up(include_str!("0014_orchestrators.sql")),
    M::up(include_str!("0009_skills.sql")),
    M::up(include_str!("0015_judge.sql")),
    M::up(include_str!("0016_overrides.sql")),
    M::up(include_str!("0017_agent_messages.sql")),
    M::up(include_str!("0018_turn_state.sql")),
    M::up(include_str!("0019_batches.sql")),
    M::up(include_str!("0020_lineage.sql")),
    M::up(include_str!("0021_turn_state_harness.sql")),
    M::up(include_str!("0022_recall_index.sql")),
    M::up(include_str!("0023_memory_provenance.sql")),
    M::up(include_str!("0024_judge_cascade.sql")),
    M::up(include_str!("0025_evidence.sql")),
    M::up(include_str!("0026_memory_why_hashes.sql")),
    M::up(include_str!("0027_kernel_state.sql")),
    M::up(include_str!("0028_judge_source.sql")),
    M::up(include_str!("0029_kernel_lease.sql")),
    M::up(include_str!("0030_rename_batch.sql")),
    M::up(include_str!("0031_failures_and_ledger.sql")),
    M::up(include_str!("0032_links.sql")),
    M::up(include_str!("0033_links_all.sql")),
    M::up(include_str!("0034_changes.sql")),
    M::up(include_str!("0035_reasons.sql")),
];

/// A project's `code.teffdb`; deleting the file loses nothing.
const CODE: &[M<'static>] = &[
    M::up(include_str!("code/0001_index.sql")),
    M::up(include_str!("code/0002_graph.sql")),
    M::up(include_str!("code/0003_tags.sql")),
    M::up(include_str!("code/0004_history.sql")),
];

/// `library/index.db`.
const LIBRARY: &[M<'static>] = &[M::up(include_str!("library/0001_index.sql"))];

pub(crate) fn project() -> Migrations<'static> {
    Migrations::from_slice(PROJECT)
}

pub(crate) fn code() -> Migrations<'static> {
    Migrations::from_slice(CODE)
}

pub(crate) fn library() -> Migrations<'static> {
    Migrations::from_slice(LIBRARY)
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrations_are_valid() {
        super::project().validate().unwrap();
        super::library().validate().unwrap();
        super::code().validate().unwrap();
    }
}
