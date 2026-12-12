//! One record as the sieve and the typed lookups see it (47-08 fills this file).

/// A recall row reduced to what a question needs: its id, date, kind, tags and text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemCard {
    pub id: String,
    pub date: String,
    pub kind: String,
    pub tags: Vec<String>,
    pub text: String,
}
