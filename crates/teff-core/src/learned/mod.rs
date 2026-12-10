//! Learned approvals: exact signatures in pinned `permissions.toml` files (ADR 0013, D10).

mod file;
mod signature;
mod store;

pub use file::entry_id;
pub use signature::{Learnable, Signature, signature_of};
pub use store::{
    Entry, EntryState, GENERALISE_AFTER, Hit, LearnError, LearnedStore, Level, PROMOTE_AFTER, Scope,
};
