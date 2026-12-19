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
    let id = id.to_lowercase();
    let id = id.strip_prefix('~').unwrap_or(&id);
    let id = id.split_once(':').map_or(id, |(plain, _)| plain);
    let name = id.rsplit_once('/').map_or(id, |(_, name)| name);
    Family::ALL.into_iter().find_map(|family| {
        let rest = name.strip_prefix(family.as_str())?;
        let release = match rest.strip_prefix('-') {
            Some(tail) if tail == "router" || tail.ends_with("-router") => Release::Router,
            Some(tail) => version(tail).map_or(Release::Alias, Release::Number),
            None if rest.is_empty() => Release::Alias,
            None => return None,
        };
        Some(Stem { family, release })
    })
}

fn version(tail: &str) -> Option<Vec<u32>> {
    tail.split('.')
        .map(|part| {
            part.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| part.parse().ok())
                .flatten()
        })
        .collect()
}

// Trailing zeros go, so that a missing part compares as 0.
fn trimmed(parts: &[u32]) -> Vec<u32> {
    let len = parts.iter().rposition(|&p| p != 0).map_or(0, |i| i + 1);
    parts[..len].to_vec()
}

// [SOT:judge:pick-latest] The highest version of `family` in the list; an alias only when no number is listed.
pub fn pick(family: Family, entries: &[ListEntry]) -> Option<Picked> {
    entries
        .iter()
        // Reversed because `max_by_key` keeps the last of equals: the first listed wins.
        .rev()
        .filter_map(|entry| {
            let stem = stem(&entry.id).filter(|s| s.family == family)?;
            let decision = entry.kind.as_deref().is_none_or(|kind| {
                kind == "decision" && entry.family.as_deref() == Some(family.as_str())
            });
            let number = match stem.release {
                Release::Number(parts) => Some(parts),
                Release::Alias => None,
                Release::Router => return None,
            };
            decision.then_some((entry, number))
        })
        // A number beats an alias (`None`), then the plain id beats a `:` variant.
        .max_by_key(|(entry, number)| {
            (number.as_deref().map(trimmed), !entry.id.contains(':'))
        })
        .map(|(entry, number)| Picked {
            id: entry.id.clone(),
            family,
            alias: number.is_none(),
            version: number
                .unwrap_or_default()
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join("."),
        })
}
