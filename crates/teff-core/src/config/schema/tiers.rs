//! Loads the tier, help, why and example of each key from `tiers.toml`.

use std::collections::HashSet;

use super::{Key, Tier};

/// One `[[key]]` entry, read into the four fields it sets.
type Row = (String, Tier, String, String, String);

// [SOT:cfg:tier] Applies the data file of key tiers to the registry rows.
pub fn apply_tiers(keys: Vec<Key>, text: &str) -> Result<Vec<Key>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| format!("tiers.toml: {e}"))?;
    let rows: Vec<Row> = match table.get("key") {
        None => Vec::new(),
        Some(toml::Value::Array(entries)) => {
            entries.iter().map(|entry| row_of(entry, &keys)).collect::<Result<Vec<_>, String>>()?
        }
        Some(_) => return Err("tiers.toml: key must be an array of tables".to_string()),
    };
    let mut seen = HashSet::new();
    for (path, ..) in &rows {
        if !seen.insert(path) {
            return Err(format!("tiers.toml: duplicate key {path}"));
        }
    }
    let mut out = keys;
    for (path, tier, help, why, example) in rows {
        if let Some(key) = out.iter_mut().find(|k| k.path == path) {
            key.tier = Some(tier);
            key.help = help;
            key.why = why;
            key.example = example;
        }
    }
    Ok(out)
}

fn row_of(entry: &toml::Value, keys: &[Key]) -> Result<Row, String> {
    let Some(table) = entry.as_table() else {
        return Err("tiers.toml: each [[key]] entry must be a table".to_string());
    };
    let Some(path) = table.get("path").and_then(|v| v.as_str()) else {
        return Err("tiers.toml: a key entry has no path string".to_string());
    };
    let path = path.to_string();
    if !keys.iter().any(|k| k.path == path) {
        return Err(format!("tiers.toml: unknown key {path}"));
    }
    let word = text_of(table, &path, "tier")?;
    let Some(tier) = Tier::parse(&word) else {
        return Err(format!("tiers.toml: bad tier {word} {path}"));
    };
    Ok((path.clone(), tier, text_of(table, &path, "help")?, text_of(table, &path, "why")?, text_of(table, &path, "example")?))
}

fn text_of(table: &toml::Table, path: &str, field: &str) -> Result<String, String> {
    table
        .get(field)
        .and_then(|v| v.as_str())
        .map(String::from)
        .ok_or_else(|| format!("tiers.toml: {path}: {field} must be a string"))
}
