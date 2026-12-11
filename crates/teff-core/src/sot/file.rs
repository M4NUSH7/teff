//! `.teff/sot.toml` on disk (plan 26.1): parsing with positions for errors, and in-place
//! `toml_edit` changes so comments and order survive a save.

use std::path::{Path, PathBuf};

use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

use super::SotError;
use super::vocab::{Keyword, MAX_ALIASES, SotSettings, check_alias, check_description, check_name, compile};

pub fn path(root: &Path) -> PathBuf {
    root.join(".teff").join("sot.toml")
}

/// Keywords with their aliases, the settings, and the document the edits go into.
type Parsed = (Vec<Keyword>, Vec<Vec<String>>, SotSettings, DocumentMut);

/// 1-based line and column of a byte offset.
fn line_col(text: &str, offset: usize) -> (u32, u32) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line as u32, column as u32)
}

fn at(text: &str, span: Option<std::ops::Range<usize>>, message: String) -> SotError {
    let (line, column) = line_col(text, span.map_or(0, |s| s.start));
    SotError::File {
        line,
        column,
        message,
    }
}

pub(super) fn parse(text: &str) -> Result<Parsed, SotError> {
    let doc = toml_edit::Document::parse(text.to_string())
        .map_err(|e| at(text, e.span(), e.message().trim().to_string()))?;
    let mut settings = SotSettings::default();
    if let Some(item) = doc.get("settings") {
        let Some(t) = item.as_table_like() else {
            return Err(at(text, item.span(), "`settings` must be a table".into()));
        };
        if let Some(v) = t.get("new_file_tag") {
            settings.new_file_tag = v
                .as_bool()
                .ok_or_else(|| at(text, v.span(), "`new_file_tag` must be true or false".into()))?;
        }
    }
    let mut keywords: Vec<Keyword> = Vec::new();
    let mut aliases: Vec<Vec<String>> = Vec::new();
    let mut spans: Vec<Option<std::ops::Range<usize>>> = Vec::new();
    if let Some(item) = doc.get("keyword") {
        let Some(tables) = item.as_array_of_tables() else {
            return Err(at(
                text,
                item.span(),
                "keywords are `[[keyword]]` tables".into(),
            ));
        };
        for t in tables.iter() {
            let k = keyword(text, t)?;
            if keywords.iter().any(|have| have.name == k.name) {
                return Err(at(text, t.span(), format!("{} is defined twice", k.name)));
            }
            keywords.push(k);
            aliases.push(alias_list(text, t)?);
            spans.push(t.get("aliases").and_then(Item::span).or_else(|| t.span()));
        }
        for (i, list) in aliases.iter().enumerate() {
            for (j, a) in list.iter().enumerate() {
                let clash = keywords.iter().any(|k| k.name.eq_ignore_ascii_case(a))
                    || list[..j].contains(a)
                    || aliases[..i].iter().any(|other| other.contains(a));
                if clash {
                    return Err(at(
                        text,
                        spans[i].clone(),
                        format!("`{a}` is a keyword name or another keyword's alias"),
                    ));
                }
            }
        }
    }
    Ok((keywords, aliases, settings, doc.into_mut()))
}

/// The `aliases` list of one keyword table; a missing key is no alias.
fn alias_list(text: &str, t: &Table) -> Result<Vec<String>, SotError> {
    let err = |item: Option<&Item>, message: String| {
        at(text, item.and_then(Item::span).or_else(|| t.span()), message)
    };
    let Some(i) = t.get("aliases") else {
        return Ok(Vec::new());
    };
    let list = i
        .as_array()
        .ok_or_else(|| err(Some(i), "`aliases` must be a list of names".into()))?;
    if list.len() > MAX_ALIASES {
        return Err(err(
            Some(i),
            format!("at most {MAX_ALIASES} aliases per keyword (this one has {})", list.len()),
        ));
    }
    let mut out = Vec::new();
    for v in list.iter() {
        let s = v
            .as_str()
            .ok_or_else(|| err(Some(i), "`aliases` must be a list of names".into()))?;
        check_alias(s).map_err(|e| err(Some(i), e))?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn keyword(text: &str, t: &Table) -> Result<Keyword, SotError> {
    let err = |item: Option<&Item>, message: String| {
        at(text, item.and_then(Item::span).or_else(|| t.span()), message)
    };
    let string = |key: &str| -> Result<Option<String>, SotError> {
        match t.get(key) {
            None => Ok(None),
            Some(i) => i
                .as_str()
                .map(|s| Some(s.to_string()))
                .ok_or_else(|| err(Some(i), format!("`{key}` must be a string"))),
        }
    };
    let name = string("name")?.ok_or_else(|| err(None, "a keyword needs a `name`".into()))?;
    check_name(&name).map_err(|e| err(t.get("name"), e))?;
    let description = string("description")?
        .ok_or_else(|| err(None, format!("{name} needs a `description`")))?;
    let description = check_description(&description).map_err(|e| err(t.get("description"), e))?;
    let active = match string("state")?.as_deref() {
        None | Some("active") => true,
        Some("inactive") => false,
        Some(other) => {
            return Err(err(
                t.get("state"),
                format!("`state` is active or inactive, not `{other}`"),
            ));
        }
    };
    let paths = match t.get("paths") {
        None => Vec::new(),
        Some(i) => {
            let list = i
                .as_array()
                .ok_or_else(|| err(Some(i), "`paths` must be a list of globs".into()))?;
            let mut out = Vec::new();
            for v in list.iter() {
                let s = v
                    .as_str()
                    .ok_or_else(|| err(Some(i), "`paths` must be a list of globs".into()))?;
                out.push(s.to_string());
            }
            compile(&out).map_err(|e| err(Some(i), e))?;
            out
        }
    };
    Ok(Keyword {
        name,
        description,
        active,
        paths,
    })
}

fn tables(doc: &mut DocumentMut) -> &mut ArrayOfTables {
    let root = doc.as_table_mut();
    if !root.get("keyword").is_some_and(Item::is_array_of_tables) {
        root.insert("keyword", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    root.get_mut("keyword")
        .and_then(Item::as_array_of_tables_mut)
        .expect("inserted above")
}

fn find<'d>(doc: &'d mut DocumentMut, name: &str) -> Option<&'d mut Table> {
    tables(doc)
        .iter_mut()
        .find(|t| t.get("name").and_then(Item::as_str) == Some(name))
}

fn paths_value(paths: &[String]) -> Item {
    let mut a = Array::new();
    for p in paths {
        a.push(p.as_str());
    }
    value(a)
}

pub(super) fn push(doc: &mut DocumentMut, k: &Keyword) {
    let mut t = Table::new();
    t.insert("name", value(k.name.as_str()));
    t.insert("description", value(k.description.as_str()));
    t.insert("state", value(if k.active { "active" } else { "inactive" }));
    if !k.paths.is_empty() {
        t.insert("paths", paths_value(&k.paths));
    }
    tables(doc).push(t);
}

/// Replaces a string value in place, keeping the key's position and comments.
pub(super) fn set_str(doc: &mut DocumentMut, name: &str, key: &str, v: &str) {
    let Some(t) = find(doc, name) else { return };
    match t.get_mut(key).and_then(Item::as_value_mut) {
        Some(slot) => {
            let decor = slot.decor().clone();
            *slot = v.into();
            *slot.decor_mut() = decor;
        }
        None => {
            t.insert(key, value(v));
        }
    }
}

pub(super) fn set_paths(doc: &mut DocumentMut, name: &str, paths: &[String]) {
    let Some(t) = find(doc, name) else { return };
    if paths.is_empty() {
        t.remove("paths");
    } else {
        t.insert("paths", paths_value(paths));
    }
}

pub(super) fn remove(doc: &mut DocumentMut, name: &str) {
    let list = tables(doc);
    let found = list
        .iter()
        .position(|t| t.get("name").and_then(Item::as_str) == Some(name));
    if let Some(i) = found {
        list.remove(i);
    }
}
