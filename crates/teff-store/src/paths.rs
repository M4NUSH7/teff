//! Where the files of one project store lie.

use std::path::{Path, PathBuf};

/// The file of the memory line inside a state folder.
pub const MEMORY_DB: &str = "memory.teffdb";
/// The file of the code line inside a state folder.
pub const CODE_DB: &str = "code.teffdb";
/// The file that holds the project id.
pub const ID_FILE: &str = "project-id";

/// `folder/memory.teffdb`, for callers that hold a state folder.
pub fn memory_db(folder: &Path) -> PathBuf {
    folder.join(MEMORY_DB)
}

// [SOT:store:paths] The files and folders of one state folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorePaths {
    state: PathBuf,
}

impl StorePaths {
    pub fn at(state: impl Into<PathBuf>) -> Self {
        Self { state: state.into() }
    }

    pub fn state(&self) -> &Path {
        &self.state
    }
    pub fn memory_db(&self) -> PathBuf {
        memory_db(&self.state)
    }
    pub fn code_db(&self) -> PathBuf {
        self.state.join(CODE_DB)
    }
    pub fn handoffs(&self) -> PathBuf {
        self.state.join("handoffs")
    }
    pub fn blobs(&self) -> PathBuf {
        self.state.join("blobs")
    }
    pub fn id_file(&self) -> PathBuf {
        self.state.join(ID_FILE)
    }
}
