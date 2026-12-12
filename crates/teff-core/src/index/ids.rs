//! Stable symbol ids: 8 lowercase base32 characters of SHA-256.

use sha2::{Digest, Sha256};

use super::SymbolId;
use super::lang::SymbolKind;

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// `id` without a leading `sym:`; any other text comes back as it is.
pub fn strip(id: &str) -> &str {
    id.strip_prefix("sym:").unwrap_or(id)
}

// [SOT:nav:typed-ids] How an id is printed: bare, or with `sym:` when `typed`.
pub fn shown(id: &SymbolId, typed: bool) -> String {
    if typed {
        format!("sym:{}", id.0)
    } else {
        id.0.clone()
    }
}

/// Identity string for the first occurrence of a key.
pub(crate) fn key(file: &str, qualified: &str, kind: SymbolKind) -> String {
    format!("{file}\n{qualified}\n{}", kind.as_str())
}

/// Identity string for the `n`th occurrence (`n >= 2`) or a collision suffix.
pub(crate) fn keyed(file: &str, qualified: &str, kind: SymbolKind, n: u32) -> String {
    format!("{file}\n{qualified}\n{}\n{n}", kind.as_str())
}

pub(crate) fn hash8(identity: &str) -> String {
    base32_8(&Sha256::digest(identity.as_bytes()))
}

/// RFC 4648 lowercase base32, first 8 characters, no padding.
fn base32_8(bytes: &[u8]) -> String {
    let mut acc: u64 = 0;
    let mut bits: u32 = 0;
    let mut out = String::with_capacity(8);
    for &b in bytes {
        acc = (acc << 8) | u64::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 31) as usize;
            out.push(ALPHABET[idx] as char);
            if out.len() == 8 {
                return out;
            }
        }
    }
    out
}

/// Assign ids to `(file, qualified, kind)` rows in source order.
///
/// Same key twice in one file: the second and later get `\n{n}` with `n = 2, 3, …`.
/// A hash collision between different keys is resolved the same way, in sorted
/// key order.
pub(crate) fn assign(rows: &mut [IdRow]) {
    // Intra-file duplicate keys, in the order rows are given (source order).
    let mut seen: std::collections::HashMap<(String, String, String), u32> =
        std::collections::HashMap::new();
    for row in rows.iter_mut() {
        let k = (
            row.file.clone(),
            row.qualified.clone(),
            row.kind.as_str().to_string(),
        );
        let n = seen.entry(k).and_modify(|c| *c += 1).or_insert(1);
        row.n = *n;
        row.identity = if row.n == 1 {
            key(&row.file, &row.qualified, row.kind)
        } else {
            keyed(&row.file, &row.qualified, row.kind, row.n)
        };
        row.id = hash8(&row.identity);
    }

    // Cross-key collisions: keep the sorted-first identity, rehash the rest.
    loop {
        let mut buckets: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (i, row) in rows.iter().enumerate() {
            buckets.entry(row.id.clone()).or_default().push(i);
        }
        let colliding: Vec<Vec<usize>> = buckets.into_values().filter(|v| v.len() > 1).collect();
        if colliding.is_empty() {
            break;
        }
        for mut group in colliding {
            group.sort_by(|&a, &b| rows[a].identity.cmp(&rows[b].identity));
            // First in sorted identity order keeps the id; others take the next free n.
            for &i in &group[1..] {
                let mut n = rows[i].n.max(1) + 1;
                loop {
                    let ident = keyed(&rows[i].file, &rows[i].qualified, rows[i].kind, n);
                    let id = hash8(&ident);
                    if !rows.iter().enumerate().any(|(j, r)| j != i && r.id == id) {
                        rows[i].n = n;
                        rows[i].identity = ident;
                        rows[i].id = id;
                        break;
                    }
                    n += 1;
                }
            }
        }
    }
}

pub(crate) struct IdRow {
    pub file: String,
    pub qualified: String,
    pub kind: SymbolKind,
    pub n: u32,
    pub identity: String,
    pub id: String,
}

impl IdRow {
    pub fn new(file: &str, qualified: &str, kind: SymbolKind) -> Self {
        Self {
            file: file.to_string(),
            qualified: qualified.to_string(),
            kind,
            n: 1,
            identity: String::new(),
            id: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{IdRow, assign, hash8, key};
    use crate::index::lang::SymbolKind;

    #[test]
    fn pins_known_id() {
        let ident = key("src/lib.rs", "add", SymbolKind::Function);
        assert_eq!(hash8(&ident), "nt5vg7eq");
    }

    #[test]
    fn duplicate_keys_get_n_suffix() {
        let mut rows = vec![
            IdRow::new("a.rs", "f", SymbolKind::Function),
            IdRow::new("a.rs", "f", SymbolKind::Function),
        ];
        assign(&mut rows);
        assert_ne!(rows[0].id, rows[1].id);
        assert_eq!(rows[0].n, 1);
        assert_eq!(rows[1].n, 2);
        assert!(rows[1].identity.ends_with('\n') || rows[1].identity.contains('\n'));
        assert!(rows[1].identity.ends_with("2"));
    }
}
