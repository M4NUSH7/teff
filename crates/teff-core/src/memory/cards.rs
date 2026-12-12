//! One record as the sieve and the typed lookups see it (47-08 fills this file).

use teff_store::Db;

use super::Result;

/// A recall row reduced to what a question needs: its id, date, kind, tags and text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemCard {
    pub id: String,
    pub date: String,
    pub kind: String,
    pub tags: Vec<String>,
    pub text: String,
}

/// `ID | DATE | KIND | TAGS | TEXT` on one line; tags joined by `,`, `-` when there are none.
pub fn card_text(_card: &MemCard) -> String {
    unimplemented!("47-08: card_text")
}

/// The cards of the ids that exist, in the order of `ids`.
pub fn load_cards(_db: &Db, _ids: &[String]) -> Result<Vec<MemCard>> {
    unimplemented!("47-08: load_cards")
}

/// Every recall row as a card, newest first, superseded rows included.
pub fn all_cards(_db: &Db) -> Result<Vec<MemCard>> {
    unimplemented!("47-08: all_cards")
}

/// The number of recall rows.
pub fn count_cards(_db: &Db) -> Result<usize> {
    unimplemented!("47-08: count_cards")
}
