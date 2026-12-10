//! Index errors. Per-file parse failures are recorded, not returned.

use std::io;
use std::path::PathBuf;

use teff_store::StoreError;

/// Failures of the public index API. A single file that cannot be read or
/// parsed does not produce this; it is stored on that file and in `errors`.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{op} {path}: {source}")]
    Io {
        op: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, IndexError>;

pub(crate) fn io(
    op: &'static str,
    path: impl Into<PathBuf>,
) -> impl FnOnce(io::Error) -> IndexError {
    let path = path.into();
    move |source| IndexError::Io { op, path, source }
}
