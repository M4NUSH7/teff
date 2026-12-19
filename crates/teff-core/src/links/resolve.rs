//! From a text to the records it names.

use std::path::Path;

use teff_store::Db;

/// The typed ids `text` names: a full id, a unique prefix (every match when two share it), a path, a tag or recall's search.
pub fn resolve(db: &Db, root: &Path, text: &str) -> teff_store::Result<Vec<String>> {
    let _ = (db, root, text);
    unimplemented!("54-05: links::resolve")
}
