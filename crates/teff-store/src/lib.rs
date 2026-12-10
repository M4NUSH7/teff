//! Persistent state: the `~/.teff/` layout, the project library (`library/index.db`), and
//! each project's `teff.db` with its migrations, writer thread and content-addressed blobs.
//!
//! A leaf crate with no async runtime. Writes go through one OS thread per database; reads
//! open their own connections. Async callers wrap waited calls in `spawn_blocking`.
//! Nothing is ever written into a repository.

pub mod blobs;
pub mod db;
pub mod error;
pub mod evidence;
pub mod home;
pub mod library;
mod migrations;
pub mod project;
pub mod rows;

pub use db::Db;
pub use error::{Result, StoreError};
pub use home::TeffHome;
pub use library::{Library, ProjectRow};
pub use project::ProjectRef;

/// A UUID v7 as 32 lowercase hex characters; ids made in sequence sort in creation order.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

/// Unix time in milliseconds, the only time format of this crate.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
