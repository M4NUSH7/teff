//! Pure structural pattern parsing, matching and capture expansion.

mod captures;
mod expand;
mod grammar;
mod matcher;
mod pattern;

use crate::index::Lang;
use std::ops::Range;

pub use captures::{Capture, Captures};
pub use expand::expand;
pub use matcher::{find_all, match_at};
pub use pattern::Pattern;

const MAX_SOURCE: usize = 1024 * 1024;
const VISIT_BUDGET: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StructError {
    #[error("unsupported language")]
    UnsupportedLang,
    #[error("bad pattern: {0}")]
    BadPattern(String),
    #[error("empty pattern")]
    PatternEmpty,
    #[error("parse: {0}")]
    Parse(String),
    #[error("source exceeds 1 MiB")]
    TooLarge,
    #[error("unknown metavariable: {0}")]
    UnknownMetavar(String),
}

#[derive(Debug)]
pub struct Tree {
    source: String,
    lang: Lang,
    tree: tree_sitter::Tree,
}

impl Tree {
    pub fn parse(source: &str, lang: Lang) -> Result<Tree, StructError> {
        if source.len() > MAX_SOURCE {
            return Err(StructError::TooLarge);
        }
        Ok(Self {
            source: source.to_owned(),
            lang,
            tree: grammar::parse(source, lang)?,
        })
    }

    pub fn root(&self) -> NodeRef<'_> {
        NodeRef {
            node: self.tree.root_node(),
            source: &self.source,
            lang: self.lang,
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn lang(&self) -> Lang {
        self.lang
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NodeRef<'t> {
    pub(crate) node: tree_sitter::Node<'t>,
    pub(crate) source: &'t str,
    pub(crate) lang: Lang,
}

impl<'t> NodeRef<'t> {
    pub fn kind(&self) -> &'static str {
        grammar::kind(self.node.kind())
    }
    pub fn text(&self) -> &'t str {
        &self.source[self.byte_range()]
    }
    pub fn start_line(&self) -> u32 {
        self.node.start_position().row as u32 + 1
    }
    pub fn end_line(&self) -> u32 {
        self.node.end_position().row as u32 + 1
    }
    pub fn start_col(&self) -> u32 {
        self.node.start_position().column as u32 + 1
    }
    pub fn byte_range(&self) -> Range<usize> {
        self.node.byte_range()
    }
    pub fn parent(&self) -> Option<NodeRef<'t>> {
        self.node.parent().map(|node| self.with_node(node))
    }
    pub fn named_children(&self) -> Vec<NodeRef<'t>> {
        (0..self.node.named_child_count())
            .filter_map(|i| self.node.named_child(i as u32))
            .map(|node| self.with_node(node))
            .collect()
    }
    pub fn children(&self) -> Vec<NodeRef<'t>> {
        (0..self.node.child_count())
            .filter_map(|i| self.node.child(i))
            .map(|node| self.with_node(node))
            .collect()
    }
    pub fn is_named(&self) -> bool {
        self.node.is_named()
    }
    pub fn id(&self) -> usize {
        self.node.id()
    }
    pub(crate) fn with_node(&self, node: tree_sitter::Node<'t>) -> Self {
        Self { node, ..*self }
    }
    pub(crate) fn valid(&self) -> bool {
        !self.node.has_error() && !self.node.is_missing() && !self.node.is_error()
    }
}

#[derive(Debug)]
pub struct Match<'t> {
    pub node: NodeRef<'t>,
    pub end_byte: usize,
    pub captures: Captures<'t>,
}

struct Budget(usize);

impl Budget {
    fn new() -> Self {
        Self(VISIT_BUDGET)
    }
    fn spend(&mut self, amount: usize) -> bool {
        if self.0 < amount {
            self.0 = 0;
            false
        } else {
            self.0 -= amount;
            true
        }
    }
}

fn ignored(node: tree_sitter::Node<'_>) -> bool {
    node.kind().contains("comment") || (!node.is_named() && matches!(node.kind(), "," | ";"))
}
