//! Reading a model id of a decision family, and taking the latest from a list.

use crate::decisions::{Family, Picked};

/// What the tail of an id says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Release {
    /// The dotted parts of a version.
    Number(Vec<u32>),
    Alias,
    Router,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stem {
    pub family: Family,
    pub release: Release,
}

/// One entry of a provider's model list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListEntry {
    pub id: String,
    /// The list's own `type`, when it gives one.
    pub kind: Option<String>,
    /// The list's own `family`, when it gives one.
    pub family: Option<String>,
}

// [SOT:judge:families] The family and release of a model id; `None` for every other model.
pub fn stem(id: &str) -> Option<Stem> {
    let _ = id;
    unimplemented!("54-32: stem")
}

// [SOT:judge:pick-latest] The highest version of `family` in the list; an alias only when no number is listed.
pub fn pick(family: Family, entries: &[ListEntry]) -> Option<Picked> {
    let _ = (family, entries);
    unimplemented!("54-32: pick")
}
