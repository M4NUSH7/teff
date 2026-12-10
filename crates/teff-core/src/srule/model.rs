use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{index::Lang, structural::Pattern};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

// [SOT:srule:model] Public metadata and private compiled expressions form seam S2.
#[derive(Clone, Debug)]
pub struct Rule {
    pub id: String,
    pub languages: Vec<Lang>,
    pub severity: Severity,
    pub message: String,
    pub note: Option<String>,
    pub fix: Option<String>,
    pub(super) expression: Expr,
    pub(super) constraints: BTreeMap<String, Expr>,
}

#[derive(Clone, Debug, Default)]
pub struct RuleSet(pub(super) BTreeMap<String, Rule>);

impl RuleSet {
    pub fn for_lang(&self, lang: Lang) -> impl Iterator<Item = &Rule> {
        self.0
            .values()
            .filter(move |rule| rule.languages.contains(&lang))
    }

    pub fn get(&self, id: &str) -> Option<&Rule> {
        self.0.get(id)
    }

    pub fn ids(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }
}

#[derive(Clone, Debug)]
pub(super) struct CompiledPattern {
    pub patterns: Vec<Pattern>,
    pub wildcard: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Expr {
    pub pattern: Option<CompiledPattern>,
    pub kind: Option<String>,
    pub regex: Option<Regex>,
    pub all: Vec<Expr>,
    pub any: Option<Vec<Expr>>,
    pub not: Option<Box<Expr>>,
    pub inside: Option<Relation>,
    pub has: Option<Relation>,
}

#[derive(Clone, Debug)]
pub(super) struct Relation {
    pub expression: Box<Expr>,
    pub neighbor: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawRule {
    pub id: String,
    pub language: Languages,
    pub severity: Severity,
    pub message: String,
    pub note: Option<String>,
    pub fix: Option<String>,
    pub rule: RawExpr,
    #[serde(default)]
    pub constraints: BTreeMap<String, RawExpr>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Languages {
    One(String),
    Many(Vec<String>),
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawExpr {
    pub pattern: Option<String>,
    pub kind: Option<String>,
    pub regex: Option<String>,
    pub all: Option<Vec<RawExpr>>,
    pub any: Option<Vec<RawExpr>>,
    pub not: Option<Box<RawExpr>>,
    pub inside: Option<toml::Table>,
    pub has: Option<toml::Table>,
}
