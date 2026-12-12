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

/// The recall columns a card is built from: id, kind, at, keys_tag, line.
type Row = (String, String, i64, String, String);

fn to_card(r: Row) -> MemCard {
    MemCard {
        id: r.0,
        date: chrono::DateTime::from_timestamp_millis(r.2)
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        kind: r.1,
        tags: r.3.split_whitespace().map(str::to_string).collect(),
        text: r.4,
    }
}

/// `ID | DATE | KIND | TAGS | TEXT` on one line; tags joined by `,`, `-` when there are none.
pub fn card_text(card: &MemCard) -> String {
    let tags = if card.tags.is_empty() { "-".to_string() } else { card.tags.join(",") };
    format!("{} | {} | {} | {} | {}", card.id, card.date, card.kind, tags, card.text)
}

/// The cards of the ids that exist, in the order of `ids`.
pub fn load_cards(db: &Db, ids: &[String]) -> Result<Vec<MemCard>> {
    db.flush()?;
    let found = db.read(|c| {
        let mut stmt = c.prepare("SELECT id, kind, at, keys_tag, line FROM recall_rows WHERE id = ?1")?;
        let mut out: Vec<Row> = Vec::new();
        for id in ids {
            let mut rows = stmt.query([id.as_str()])?;
            while let Some(r) = rows.next()? {
                out.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?));
            }
        }
        Ok(out)
    })?;
    Ok(found.into_iter().map(to_card).collect())
}

/// Every recall row as a card, newest first, superseded rows included.
pub fn all_cards(db: &Db) -> Result<Vec<MemCard>> {
    db.flush()?;
    let found = db.read(|c| {
        let mut stmt = c.prepare("SELECT id, kind, at, keys_tag, line FROM recall_rows ORDER BY at DESC, id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<Row>>>()?)
    })?;
    Ok(found.into_iter().map(to_card).collect())
}

/// The number of recall rows.
pub fn count_cards(db: &Db) -> Result<usize> {
    db.flush()?;
    let n: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM recall_rows", [], |r| r.get(0))?))?;
    Ok(n as usize)
}