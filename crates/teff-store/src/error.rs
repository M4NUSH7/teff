//! The one error type of the crate.

use std::path::PathBuf;

/// Every public function of `teff-store` returns this error.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{op} {path}: {source}")]
    Io {
        op: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("migration: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    #[error("no home directory found; set TEFF_HOME")]
    NoHome,
    #[error("no project matches `{0}`")]
    NotFound(String),
    #[error("more than one project is named `{name}`; use an id: {}", ids.join(", "))]
    Ambiguous { name: String, ids: Vec<String> },
    #[error("the store writer thread has stopped")]
    WriterGone,
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Wraps an `std::io::Error` with the operation and the path it failed on.
pub(crate) fn io(
    op: &'static str,
    path: impl Into<PathBuf>,
) -> impl FnOnce(std::io::Error) -> StoreError {
    let path = path.into();
    move |source| StoreError::Io { op, path, source }
}
