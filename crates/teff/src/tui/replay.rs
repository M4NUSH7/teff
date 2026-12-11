//! The transcript of a resumed session, rebuilt from the project store as blocks (43-12 fills it).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-12 fills the body")]

use std::path::Path;

use super::block::Block;

// [SOT:tui:replay] the earlier conversation of a session as blocks: user echoes, agent text and tool head lines
/// The blocks of `session`'s conversation in the store at `db_path`; `folder` is the project folder for image blobs.
pub fn load(db_path: &Path, session: &str, folder: &Path) -> Result<Vec<Block>, String> {
    unimplemented!()
}
