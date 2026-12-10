use super::StructError;
use crate::index::Lang;
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use tree_sitter::{Language, Parser, Tree};

thread_local! {
    static PARSERS: RefCell<HashMap<Lang, Parser>> = RefCell::new(HashMap::new());
}

pub(super) fn kind(kind: &str) -> &'static str {
    static KINDS: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut kinds = KINDS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(kind) = kinds.get(kind) {
        return kind;
    }
    // The six fixed grammars bound the interned vocabulary required by the public static lifetime.
    kinds
        .entry(kind.to_owned())
        .or_insert_with(|| Box::leak(kind.to_owned().into_boxed_str()))
}

fn language(lang: Lang) -> Language {
    match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
    }
}

pub(super) fn parse(source: &str, lang: Lang) -> Result<Tree, StructError> {
    PARSERS.with(|parsers| {
        let mut parsers = parsers.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(entry) = parsers.entry(lang) {
            let mut parser = Parser::new();
            parser
                .set_language(&language(lang))
                .map_err(|e| StructError::Parse(e.to_string()))?;
            entry.insert(parser);
        }
        parsers
            .get_mut(&lang)
            .and_then(|parser| parser.parse(source, None))
            .ok_or_else(|| StructError::Parse(format!("could not parse {}", lang.as_str())))
    })
}
