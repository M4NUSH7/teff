//! The wiring list: everything installed into the engine at session open. Each later
//! deliverable adds exactly one line calling a function in its own module, in the order the
//! spec fixes (`tools::install`, `policy::install`, `commands::install`, `code_tool::install`,
//! `sot::install`, `plan_gate::install`, `gate::install`, `workflow::install`, `subagents::install`, `git::install`,
//! `memory::install`, `skills::install`, `decide_tool::install`, `mcp::install`, `lifecycle::install`). A line is added
//! by its deliverable only, and lines keep that order whatever the merge order.

use std::sync::Arc;

use super::Prepared;
use crate::context::InstructionsPart;
use crate::engine::EngineBuilder;
use crate::hooks::builtin::{FactWriter, IndexMarker};

pub(crate) fn assemble(b: &mut EngineBuilder, p: &Prepared) {
    // Built-ins of the agent loop.
    if let Some(facts) = b.facts().cloned() {
        b.hook(Arc::new(FactWriter::new(facts)));
    }
    if let (Some(index), Some(db)) = (b.index().cloned(), b.db().cloned()) {
        b.hook(Arc::new(IndexMarker::new(index, db)));
    }
    b.prefix_part(Arc::new(InstructionsPart));
    crate::tools::install(b, p);
    crate::policy::install(b, p);
    crate::commands::install(b, p);
    crate::policy::install_late(b, p);
    crate::perm_cmd::install(b, p);
    crate::code_tool::install(b, p);
    crate::sot::install(b, p);
    crate::plan_gate::install(b, p);
    crate::gate::install(b, p);
    crate::memory::install(b, p);
    crate::workflow::install(b, p);
    crate::kernel::install(b, p);
    crate::git::install(b, p);
    crate::mailbox::install(b, p);
    crate::user_shell::install(b, p);
    crate::subagents::install(b, p);
    crate::contract::install(b, p);
    crate::skills::install(b, p);
    crate::decide_tool::install(b, p);
    crate::help_tool::install(b, p);
    crate::modellist::install(b, p);
    crate::mcp::install(b, p);
    crate::lifecycle::install(b, p);
    crate::batch::install(b, p);
}
