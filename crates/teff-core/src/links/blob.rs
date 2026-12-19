//! The hash git gives a content.

use std::path::Path;

/// The object format of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

/// `extensions.objectformat` of the repository at `root`; SHA-1 without one.
pub fn object_format(root: &Path) -> ObjectFormat {
    let _ = root;
    unimplemented!("54-05: object format")
}

/// `git hash-object` of `bytes`, as lower-case hex.
pub fn blob_of(bytes: &[u8], format: ObjectFormat) -> String {
    let _ = (bytes, format);
    unimplemented!("54-05: blob id")
}
