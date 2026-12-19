//! The first line of every record the model sees: `id | kind | date | summary | links`.

use super::Relation;

/// Most characters of the summary cell.
pub const SUMMARY_CHARS: usize = 90;

/// Most links shown; the rest are counted.
pub const SHOWN_LINKS: usize = 4;

/// One link of a record; `rel` is empty for a plain reference such as a symbol's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadLink {
    pub rel: Option<Relation>,
    /// The shown id of the other end.
    pub id: String,
    pub inferred: bool,
}

/// What a header line is made from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rec {
    /// The shown id, such as `mem:1a2b3c4d`.
    pub id: String,
    pub kind: String,
    /// Milliseconds since 1970.
    pub at: Option<i64>,
    pub summary: String,
    pub links: Vec<HeadLink>,
    pub stale: bool,
}

// [SOT:links:header] Five cells in one order; recorded links come before inferred ones.
pub fn header(rec: &Rec) -> String {
    let kind = if rec.stale { format!("{} stale", rec.kind) } else { rec.kind.clone() };
    let date = rec
        .at
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map_or_else(|| "-".to_string(), |d| d.format("%Y-%m-%d").to_string());
    format!("{} | {kind} | {date} | {} | {}", rec.id, summary(&rec.summary), links(&rec.links))
}

fn summary(text: &str) -> String {
    let flat = text.replace('|', "/").split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return "-".to_string();
    }
    let Some((end, next)) = flat.char_indices().nth(SUMMARY_CHARS) else {
        return flat;
    };
    let head = &flat[..end];
    match head.rfind(' ') {
        Some(space) if next != ' ' => head[..space].to_string(),
        _ => head.trim_end().to_string(),
    }
}

fn links(all: &[HeadLink]) -> String {
    let mut ordered: Vec<&HeadLink> = all.iter().collect();
    ordered.sort_by_key(|l| l.inferred);
    let mut cells: Vec<String> = ordered
        .iter()
        .take(SHOWN_LINKS)
        .map(|l| {
            let mark = if l.inferred { "~" } else { "" };
            match l.rel {
                Some(rel) => format!("{mark}{}:{}", rel.as_str(), l.id),
                None => format!("{mark}{}", l.id),
            }
        })
        .collect();
    if all.len() > SHOWN_LINKS {
        cells.push(format!("+{}", all.len() - SHOWN_LINKS));
    }
    if cells.is_empty() { "-".to_string() } else { cells.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::{HeadLink, Rec, Relation, header};

    fn link(rel: Relation, id: &str, inferred: bool) -> HeadLink {
        HeadLink { rel: Some(rel), id: id.to_string(), inferred }
    }

    #[test]
    fn five_cells_in_one_order() {
        let rec = Rec {
            id: "mem:1a2b".into(),
            kind: "decision".into(),
            at: Some(86_400_000),
            summary: "Keep  the\nstore | small".into(),
            links: vec![link(Relation::MadeBy, "turn:9f", false)],
            stale: false,
        };
        assert_eq!(header(&rec), "mem:1a2b | decision | 1970-01-02 | Keep the store / small | made-by:turn:9f");
    }

    #[test]
    fn nothing_known_still_gives_five_cells() {
        let rec = Rec { id: "tag:store".into(), kind: "tag".into(), ..Rec::default() };
        assert_eq!(header(&rec), "tag:store | tag | - | - | -");
    }

    #[test]
    fn recorded_links_come_first_then_a_count() {
        let mut links = vec![link(Relation::Explains, "mem:i", true)];
        links.extend((1..=6).map(|n| link(Relation::Cites, &format!("src:{n}"), false)));
        let rec = Rec { id: "commit:00".into(), kind: "commit".into(), links, stale: true, ..Rec::default() };
        assert_eq!(header(&rec), "commit:00 | commit stale | - | - | cites:src:1 cites:src:2 cites:src:3 cites:src:4 +3");
    }

    #[test]
    fn an_inferred_link_is_marked() {
        let plain = HeadLink { rel: None, id: "f:a.rs:1-2".into(), inferred: false };
        let rec = Rec { id: "sym:ab".into(), kind: "symbol".into(), links: vec![link(Relation::Explains, "mem:i", true), plain], ..Rec::default() };
        assert_eq!(header(&rec), "sym:ab | symbol | - | - | f:a.rs:1-2 ~explains:mem:i");
    }

    #[test]
    fn the_summary_is_cut_at_a_word() {
        let rec = Rec { id: "a".into(), kind: "k".into(), summary: "word ".repeat(40), ..Rec::default() };
        let cell = header(&rec).split(" | ").nth(3).map(str::to_string).unwrap_or_default();
        assert_eq!(cell, "word ".repeat(18).trim_end());
    }
}
