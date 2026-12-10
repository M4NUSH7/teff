//! Grammar queries and the capture-name contract.
use crate::transcript::{Lang, Tok};
use std::sync::OnceLock;

pub struct Grammar {
    pub language: tree_sitter::Language,
    pub query: tree_sitter::Query,
    pub tokens: Vec<Option<Tok>>,
}

/// Longest dotted prefix wins; a family matches only at a dot boundary.
pub fn token(name: &str) -> Option<Tok> {
    const TABLE: &[(&str, Tok)] = &[
        ("keyword", Tok::Keyword),
        ("conditional", Tok::Keyword),
        ("repeat", Tok::Keyword),
        ("include", Tok::Keyword),
        ("exception", Tok::Keyword),
        ("storageclass", Tok::Keyword),
        ("tag", Tok::Keyword),
        ("text.title", Tok::Keyword),
        ("function", Tok::Function),
        ("method", Tok::Function),
        ("type", Tok::Type),
        ("constructor", Tok::Type),
        ("class", Tok::Type),
        ("enum", Tok::Type),
        ("struct", Tok::Type),
        ("interface", Tok::Type),
        ("namespace", Tok::Type),
        ("module", Tok::Type),
        ("string", Tok::String),
        ("character", Tok::String),
        ("escape", Tok::String),
        ("text.literal", Tok::String),
        ("text.uri", Tok::String),
        ("number", Tok::Number),
        ("float", Tok::Number),
        ("boolean", Tok::Number),
        ("constant", Tok::Number),
        ("comment", Tok::Comment),
        ("attribute", Tok::Attribute),
        ("decorator", Tok::Attribute),
        ("annotation", Tok::Attribute),
        ("function.macro", Tok::Attribute),
        ("macro", Tok::Attribute),
        ("tag.attribute", Tok::Attribute),
        ("property", Tok::Property),
        ("field", Tok::Property),
        ("string.special.key", Tok::Property),
        ("label", Tok::Property),
    ];
    TABLE
        .iter()
        .filter(|(prefix, _)| {
            name == *prefix
                || name
                    .strip_prefix(prefix)
                    .is_some_and(|s| s.starts_with('.'))
        })
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, token)| *token)
}

static GRAMMARS: [OnceLock<Option<Grammar>>; 19] = [const { OnceLock::new() }; 19];

pub fn get(lang: Lang) -> Option<&'static Grammar> {
    let slot = match lang {
        Lang::Rust => 0,
        Lang::TypeScript => 1,
        Lang::Tsx => 2,
        Lang::JavaScript => 3,
        Lang::Python => 4,
        Lang::Go => 5,
        Lang::Json => 6,
        Lang::Toml => 7,
        Lang::Yaml => 8,
        Lang::Bash => 9,
        Lang::PowerShell => 10,
        Lang::C => 11,
        Lang::Cpp => 12,
        Lang::CSharp => 13,
        Lang::Java => 14,
        Lang::Html => 15,
        Lang::Css => 16,
        Lang::Sql => 17,
        Lang::Markdown => 18,
        Lang::Lexed(_) => return None,
    };
    GRAMMARS[slot].get_or_init(|| build(lang)).as_ref()
}

fn build(lang: Lang) -> Option<Grammar> {
    let (language, source): (tree_sitter::Language, String) = match lang {
        Lang::Rust => (
            tree_sitter_rust::LANGUAGE.into(),
            format!(
                "{}\n(ERROR \"fn\" . (identifier) @function)",
                tree_sitter_rust::HIGHLIGHTS_QUERY
            ),
        ),
        Lang::TypeScript => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            format!(
                "{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY
            ),
        ),
        Lang::Tsx => (
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            format!(
                "{}\n{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY
            ),
        ),
        Lang::JavaScript => (
            tree_sitter_javascript::LANGUAGE.into(),
            format!(
                "{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY
            ),
        ),
        Lang::Python => (
            tree_sitter_python::LANGUAGE.into(),
            tree_sitter_python::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Go => (
            tree_sitter_go::LANGUAGE.into(),
            tree_sitter_go::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Json => (
            tree_sitter_json::LANGUAGE.into(),
            tree_sitter_json::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Toml => (
            tree_sitter_toml_ng::LANGUAGE.into(),
            tree_sitter_toml_ng::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Yaml => (
            tree_sitter_yaml::LANGUAGE.into(),
            tree_sitter_yaml::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Bash => (
            tree_sitter_bash::LANGUAGE.into(),
            tree_sitter_bash::HIGHLIGHT_QUERY.into(),
        ),
        Lang::PowerShell => (
            tree_sitter_powershell::LANGUAGE.into(),
            tree_sitter_powershell::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::C => (
            tree_sitter_c::LANGUAGE.into(),
            tree_sitter_c::HIGHLIGHT_QUERY.into(),
        ),
        Lang::Cpp => (
            tree_sitter_cpp::LANGUAGE.into(),
            format!(
                "{}\n{}",
                tree_sitter_c::HIGHLIGHT_QUERY,
                tree_sitter_cpp::HIGHLIGHT_QUERY
            ),
        ),
        Lang::CSharp => (
            tree_sitter_c_sharp::LANGUAGE.into(),
            tree_sitter_c_sharp::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Java => (
            tree_sitter_java::LANGUAGE.into(),
            tree_sitter_java::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Html => (
            tree_sitter_html::LANGUAGE.into(),
            tree_sitter_html::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Css => (
            tree_sitter_css::LANGUAGE.into(),
            tree_sitter_css::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Sql => (
            tree_sitter_sequel::LANGUAGE.into(),
            tree_sitter_sequel::HIGHLIGHTS_QUERY.into(),
        ),
        Lang::Markdown => (
            tree_sitter_md::LANGUAGE.into(),
            tree_sitter_md::HIGHLIGHT_QUERY_BLOCK.into(),
        ),
        Lang::Lexed(_) => return None,
    };
    compile(language, &source)
}

pub(super) fn compile(language: tree_sitter::Language, source: &str) -> Option<Grammar> {
    let query = tree_sitter::Query::new(&language, source).ok()?;
    let tokens = query
        .capture_names()
        .iter()
        .map(|name| token(name))
        .collect();
    Some(Grammar {
        language,
        query,
        tokens,
    })
}
