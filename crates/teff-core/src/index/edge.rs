//! The relations of the code graph.

use super::extract::extract;
use super::lang::Lang;
use super::resolve::{FileView, IndexedSym, relations_all};

/// What one end of an edge has to do with the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EdgeKind {
    Contains,
    Calls,
    Imports,
    UsesType,
    Implements,
    Tests,
    Tagged,
    ChangesWith,
}

impl EdgeKind {
    pub const ALL: [EdgeKind; 8] = [
        EdgeKind::Contains,
        EdgeKind::Calls,
        EdgeKind::Imports,
        EdgeKind::UsesType,
        EdgeKind::Implements,
        EdgeKind::Tests,
        EdgeKind::Tagged,
        EdgeKind::ChangesWith,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Contains => "contains",
            EdgeKind::Calls => "calls",
            EdgeKind::Imports => "imports",
            EdgeKind::UsesType => "uses-type",
            EdgeKind::Implements => "implements",
            EdgeKind::Tests => "tests",
            EdgeKind::Tagged => "tagged",
            EdgeKind::ChangesWith => "changes-with",
        }
    }

    pub fn parse(text: &str) -> Option<EdgeKind> {
        EdgeKind::ALL.into_iter().find(|k| k.as_str() == text)
    }
}

/// Whether the source text states the relation or it was derived from names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EdgeOrigin {
    Extracted,
    Inferred,
}

impl EdgeOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeOrigin::Extracted => "extracted",
            EdgeOrigin::Inferred => "inferred",
        }
    }
}

// [SOT:index:edge] One relation; an end is a symbol id, `f:<path>`, `pkg:<name>` or `tag:<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Edge {
    pub src: String,
    pub rel: EdgeKind,
    pub dst: String,
    pub origin: EdgeOrigin,
}

/// The edges among `(path, source)` files without a store; a symbol end reads `<path>#<qualified>` (test hook).
#[doc(hidden)]
pub fn edges_in(files: &[(&str, &str)]) -> Vec<Edge> {
    let parsed: Vec<_> = files
        .iter()
        .filter_map(|(path, source)| {
            let lang = Lang::from_path(path)?;
            let facts = extract(source, lang).facts;
            let symbols: Vec<IndexedSym> = facts
                .symbols
                .iter()
                .map(|s| IndexedSym {
                    id: format!("{path}#{}", s.qualified),
                    name: s.name.clone(),
                    qualified: s.qualified.clone(),
                    kind: s.kind,
                    exported: s.exported,
                })
                .collect();
            Some((*path, lang, symbols, facts))
        })
        .collect();
    let views: Vec<FileView<'_>> = parsed
        .iter()
        .map(|(path, lang, symbols, facts)| FileView { path, lang: *lang, symbols, facts })
        .collect();
    relations_all(&views).into_iter().collect()
}
