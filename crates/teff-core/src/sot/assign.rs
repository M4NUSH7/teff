//! Mechanical keyword assignment (plan 26.4 row 5): the path rule first, then the oracle
//! `04b-gate/01` installs (judge use 16); an item neither answers goes on the untagged list.

use futures_util::future::BoxFuture;
use teff_store::now_ms;

use super::SotState;
use super::vocab::Keyword;

/// Picks one active keyword for an item, or none.
pub trait KeywordOracle: Send + Sync {
    fn pick<'a>(&'a self, item: &'a AssignItem, active: &'a [Keyword]) -> BoxFuture<'a, Option<String>>;
    /// False while nothing can answer; the reader then acts as if no oracle is set.
    fn ready(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    File,
    Decision,
    Memory,
}

impl ItemKind {
    /// The `sot_untagged.kind` value.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::File => "file",
            ItemKind::Decision => "decision",
            ItemKind::Memory => "memory",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AssignItem {
    pub kind: ItemKind,
    /// The row id, or the path for a file.
    pub reference: String,
    /// Project-relative, for the path rule.
    pub path: Option<String>,
    pub text: String,
    pub symbols: Vec<String>,
}

impl SotState {
    /// The first path-rule keyword, else the oracle's pick when it names an active keyword.
    /// `None` records the item in `sot_untagged`; a tagged item leaves it.
    pub async fn assign(&self, item: &AssignItem) -> Option<String> {
        let v = self.snapshot();
        let by_path = item
            .path
            .as_deref()
            .and_then(|p| v.tags_for_path(p).into_iter().next());
        let picked = match by_path {
            Some(k) => Some(k),
            None => match self.oracle() {
                Some(oracle) => {
                    let active: Vec<Keyword> = v.active().cloned().collect();
                    oracle.pick(item, &active).await.filter(|k| v.is_active(k))
                }
                None => None,
            },
        };
        self.record(item, picked.is_none());
        picked
    }

    fn record(&self, item: &AssignItem, untagged: bool) {
        let Some(db) = self.db() else { return };
        let (kind, reference) = (item.kind.as_str(), item.reference.clone());
        db.submit(move |tx| {
            if untagged {
                tx.execute(
                    "INSERT OR IGNORE INTO sot_untagged (kind, ref, created_at) VALUES (?1, ?2, ?3)",
                    (kind, reference, now_ms()),
                )?;
            } else {
                tx.execute(
                    "DELETE FROM sot_untagged WHERE kind = ?1 AND ref = ?2",
                    (kind, reference),
                )?;
            }
            Ok(())
        });
    }
}
