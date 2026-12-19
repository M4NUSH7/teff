//! `.teff/.gitignore`: the state folder stays out of version control.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use crate::error::{Result, io};

// [SOT:store:gitignore] Creates `.teff/.gitignore` with `state/` only when it is missing; an existing file is never changed.
pub fn ignore_state(teff_dir: &Path) -> Result<()> {
    let file = teff_dir.join(".gitignore");
    match OpenOptions::new().write(true).create_new(true).open(&file) {
        Ok(mut new) => new.write_all(b"state/\n").map_err(io("write", &file)),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(io("create", &file)(e)),
    }
}
