//! Tree-sitter extraction of definitions, calls and imports from one file.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

use super::lang::{CAPTURE_IMPL, CAPTURE_TEST, CAPTURE_TYPE_USE, Lang, SymbolKind};

const MAX_SIG: usize = 200;
const BODY_SEARCH_DEPTH: i32 = 3;

static Q_RUST: LazyLock<Query> =
    LazyLock::new(|| compile(rust_lang(), include_str!("queries/rust.scm")));
static Q_TS: LazyLock<Query> =
    LazyLock::new(|| compile(ts_lang(), include_str!("queries/typescript.scm")));
static Q_TSX: LazyLock<Query> =
    LazyLock::new(|| compile(tsx_lang(), include_str!("queries/tsx.scm")));
static Q_JS: LazyLock<Query> =
    LazyLock::new(|| compile(js_lang(), include_str!("queries/javascript.scm")));
static Q_PY: LazyLock<Query> =
    LazyLock::new(|| compile(py_lang(), include_str!("queries/python.scm")));
static Q_GO: LazyLock<Query> = LazyLock::new(|| compile(go_lang(), include_str!("queries/go.scm")));

fn rust_lang() -> Language {
    tree_sitter_rust::LANGUAGE.into()
}
fn ts_lang() -> Language {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
}
fn tsx_lang() -> Language {
    tree_sitter_typescript::LANGUAGE_TSX.into()
}
fn js_lang() -> Language {
    tree_sitter_javascript::LANGUAGE.into()
}
fn py_lang() -> Language {
    tree_sitter_python::LANGUAGE.into()
}
fn go_lang() -> Language {
    tree_sitter_go::LANGUAGE.into()
}

fn compile(lang: Language, src: &str) -> Query {
    Query::new(&lang, src).expect("index query")
}

fn language(lang: Lang) -> Language {
    match lang {
        Lang::Rust => rust_lang(),
        Lang::TypeScript => ts_lang(),
        Lang::Tsx => tsx_lang(),
        Lang::JavaScript => js_lang(),
        Lang::Python => py_lang(),
        Lang::Go => go_lang(),
    }
}

fn query_for(lang: Lang) -> &'static Query {
    match lang {
        Lang::Rust => &Q_RUST,
        Lang::TypeScript => &Q_TS,
        Lang::Tsx => &Q_TSX,
        Lang::JavaScript => &Q_JS,
        Lang::Python => &Q_PY,
        Lang::Go => &Q_GO,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RawSymbol {
    pub name: String,
    pub qualified: String,
    pub kind: SymbolKind,
    pub signature: String,
    pub start_line: u32,
    pub end_line: u32,
    pub start_byte: usize,
    pub end_byte: usize,
    pub exported: bool,
    /// SHA-256 of the symbol's lines, so a change of its body is seen.
    #[serde(default)]
    pub body_hash: String,
}

/// A type named by a symbol, or at the top level of the file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RawTypeUse {
    pub user_idx: Option<usize>,
    pub name: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RawImpl {
    pub type_name: String,
    pub trait_name: String,
    pub line: u32,
}

/// One test; `symbol_idx` is empty for a test that is a call and not a definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RawTest {
    pub name: String,
    pub symbol_idx: Option<usize>,
    pub start_line: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RawCall {
    pub caller_idx: Option<usize>,
    pub name: String,
    pub recv: Option<String>,
    pub line: u32,
    pub byte: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RawImport {
    pub source: String,
    pub names: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct FileFacts {
    pub symbols: Vec<RawSymbol>,
    pub calls: Vec<RawCall>,
    pub imports: Vec<RawImport>,
    #[serde(default)]
    pub type_uses: Vec<RawTypeUse>,
    #[serde(default)]
    pub impls: Vec<RawImpl>,
    #[serde(default)]
    pub tests: Vec<RawTest>,
    /// `(line, name)` of each SOT tag.
    #[serde(default)]
    pub tags: Vec<(u32, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredRefs {
    pub calls: Vec<StoredCall>,
    pub imports: Vec<StoredImport>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredCall {
    #[serde(rename = "in")]
    pub in_id: String,
    pub name: String,
    pub recv: Option<String>,
    pub line: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredImport {
    pub source: String,
    pub names: Vec<[String; 2]>,
}

impl StoredRefs {
    pub fn from_facts(facts: &FileFacts, ids: &[String]) -> Self {
        let calls = facts
            .calls
            .iter()
            .map(|c| StoredCall {
                in_id: c
                    .caller_idx
                    .and_then(|i| ids.get(i).cloned())
                    .unwrap_or_default(),
                name: c.name.clone(),
                recv: c.recv.clone(),
                line: c.line,
            })
            .collect();
        let imports = facts
            .imports
            .iter()
            .map(|im| StoredImport {
                source: im.source.clone(),
                names: im
                    .names
                    .iter()
                    .map(|(a, b)| [a.clone(), b.clone()])
                    .collect(),
            })
            .collect();
        Self { calls, imports }
    }

    pub fn into_facts(self, symbols: Vec<RawSymbol>, id_of: &[(String, usize)]) -> FileFacts {
        let calls = self
            .calls
            .into_iter()
            .map(|c| RawCall {
                caller_idx: if c.in_id.is_empty() {
                    None
                } else {
                    id_of.iter().find(|(id, _)| *id == c.in_id).map(|(_, i)| *i)
                },
                name: c.name,
                recv: c.recv,
                line: c.line,
                byte: 0,
            })
            .collect();
        let imports = self
            .imports
            .into_iter()
            .map(|im| RawImport {
                source: im.source,
                names: im
                    .names
                    .into_iter()
                    .map(|p| (p[0].clone(), p[1].clone()))
                    .collect(),
            })
            .collect();
        FileFacts {
            symbols,
            calls,
            imports,
            type_uses: Vec::new(),
            impls: Vec::new(),
            tests: Vec::new(),
            tags: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Extracted {
    pub facts: FileFacts,
    pub error: Option<String>,
}

/// Parse and query one file. A syntax error skips the file (no symbols).
pub(crate) fn extract(source: &str, lang: Lang) -> Extracted {
    let mut parser = Parser::new();
    if parser.set_language(&language(lang)).is_err() {
        return failed("language");
    }
    let Some(tree) = parser.parse(source, None) else {
        return failed("parse");
    };
    if tree.root_node().has_error() {
        return failed("parse");
    }
    let mut facts = collect(query_for(lang), &tree, source, lang);
    facts.tags = super::tags::scan(source);
    let lines: Vec<&str> = source.lines().collect();
    for s in &mut facts.symbols {
        let start = (s.start_line as usize).saturating_sub(1);
        let end = (s.end_line as usize).min(lines.len());
        s.body_hash = body_hash(&lines.get(start..end).unwrap_or_default().join("\n"));
    }
    Extracted { facts, error: None }
}

/// The hash kept per symbol: its lines joined by newlines, as `CodeIndex::source` returns them.
pub fn body_hash(text: &str) -> String {
    crate::sha::sha256_hex(text.as_bytes())
}

fn failed(msg: &str) -> Extracted {
    Extracted {
        facts: FileFacts {
            symbols: Vec::new(),
            calls: Vec::new(),
            imports: Vec::new(),
            type_uses: Vec::new(),
            impls: Vec::new(),
            tests: Vec::new(),
            tags: Vec::new(),
        },
        error: Some(msg.into()),
    }
}

struct PendingTypeUse {
    byte: usize,
    name: String,
    line: u32,
}

struct PendingTest {
    name: String,
    def_start: Option<usize>,
    start_line: u32,
}

fn collect(q: &Query, tree: &Tree, source: &str, lang: Lang) -> FileFacts {
    let bytes = source.as_bytes();
    let root = tree.root_node();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(q, root, bytes);

    let mut symbols: Vec<RawSymbol> = Vec::new();
    let mut pending: Vec<RawCall> = Vec::new();
    let mut imports: Vec<RawImport> = Vec::new();
    let mut pending_types: Vec<PendingTypeUse> = Vec::new();
    let mut impls: Vec<RawImpl> = Vec::new();
    let mut pending_tests: Vec<PendingTest> = Vec::new();

    while let Some(m) = matches.next() {
        let mut def_kind: Option<&str> = None;
        let mut def_node: Option<Node> = None;
        let mut name_node: Option<Node> = None;
        let mut recv_node: Option<Node> = None;
        let mut is_call = false;
        let mut import_node: Option<Node> = None;
        let mut type_use_node: Option<Node> = None;
        let mut impl_node: Option<Node> = None;
        let mut test_node: Option<Node> = None;

        for cap in m.captures() {
            let cname = q.capture_names()[cap.index as usize];
            if cname == "name" {
                name_node = Some(cap.node);
            } else if cname == "receiver" {
                recv_node = Some(cap.node);
            } else if cname == "reference.call" {
                is_call = true;
            } else if cname == "import" {
                import_node = Some(cap.node);
            } else if cname == CAPTURE_TYPE_USE {
                type_use_node = Some(cap.node);
            } else if cname == CAPTURE_IMPL {
                impl_node = Some(cap.node);
            } else if cname == CAPTURE_TEST {
                test_node = Some(cap.node);
            } else if let Some(kind) = cname.strip_prefix("definition.") {
                def_kind = Some(kind);
                def_node = Some(cap.node);
            }
        }

        if let Some(n) = import_node {
            imports.extend(read_import(n, source, lang));
            continue;
        }
        if is_call {
            let Some(named) = name_node else { continue };
            pending.push(RawCall {
                caller_idx: None,
                name: node_text(named, source),
                recv: recv_node.map(|n| collapse_ws(&node_text(n, source))),
                line: named.start_position().row as u32 + 1,
                byte: named.start_byte(),
            });
            continue;
        }
        if let Some(kind_s) = def_kind {
            let Some(mut kind) = SymbolKind::from_capture(kind_s) else {
                continue;
            };
            let Some(node) = def_node else { continue };
            let Some(named) = name_node else { continue };
            if is_local(node, lang) {
                continue;
            }
            let name = node_text(named, source);
            if kind == SymbolKind::Function && inside_type(node) {
                kind = SymbolKind::Method;
            }
            let exported = is_exported(node, &name, lang);
            symbols.push(RawSymbol {
                qualified: qualified_of(node, &name, lang, source),
                name,
                kind,
                signature: signature_of(node, source, kind, lang),
                start_line: node.start_position().row as u32 + 1,
                end_line: node.end_position().row as u32 + 1,
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                exported,
                body_hash: String::new(),
            });
            continue;
        }
        if let Some(n) = type_use_node {
            pending_types.push(PendingTypeUse {
                byte: n.start_byte(),
                name: node_text(n, source),
                line: n.start_position().row as u32 + 1,
            });
            continue;
        }
        if let Some(n) = impl_node {
            read_impl(n, source, lang, &mut impls);
            continue;
        }
        if let Some(n) = test_node {
            read_test(n, source, lang, &mut pending_tests);
        }
    }

    if lang == Lang::Python {
        collect_python_type_uses(root, source, &mut pending_types);
    }

    let mut symbols = dedupe(symbols);
    symbols.sort_by_key(|s| s.start_byte);
    apply_named_exports(root, source, lang, &mut symbols);

    pending.sort_by_key(|c| c.byte);
    for c in &mut pending {
        c.caller_idx = enclosing_index(&symbols, c.byte);
    }

    pending_types.sort_by_key(|t| (t.byte, t.name.clone()));
    pending_types.dedup_by(|a, b| a.byte == b.byte && a.name == b.name);
    let mut type_uses = Vec::new();
    for tu in pending_types {
        let user_idx = enclosing_index(&symbols, tu.byte);
        if let Some(idx) = user_idx {
            let sym = &symbols[idx];
            if sym.name == tu.name && sym.start_line == tu.line {
                continue;
            }
        }
        type_uses.push(RawTypeUse { user_idx, name: tu.name, line: tu.line });
    }

    let mut tests: Vec<RawTest> = pending_tests
        .into_iter()
        .map(|pt| {
            let symbol_idx = pt.def_start.and_then(|b| {
                symbols.iter().position(|s| s.start_byte == b && s.name == pt.name)
            });
            RawTest { name: pt.name, symbol_idx, start_line: pt.start_line }
        })
        .collect();
    tests.sort_by_key(|t| (t.start_line, t.name.clone()));
    tests.dedup_by(|a, b| {
        a.name == b.name && a.start_line == b.start_line && a.symbol_idx == b.symbol_idx
    });
    impls.sort_by_key(|i| (i.line, i.type_name.clone(), i.trait_name.clone()));
    impls.dedup_by(|a, b| {
        a.line == b.line && a.type_name == b.type_name && a.trait_name == b.trait_name
    });

    FileFacts {
        symbols,
        calls: pending,
        imports,
        type_uses,
        impls,
        tests,
        tags: Vec::new(),
    }
}

fn read_impl(n: Node, source: &str, lang: Lang, out: &mut Vec<RawImpl>) {
    let line = n.start_position().row as u32 + 1;
    match lang {
        Lang::Rust => {
            let Some(type_name) = impl_type_name(n, source) else {
                return;
            };
            let Some(trait_node) = rust_trait_node(n) else {
                return;
            };
            let trait_name = type_ident(trait_node, source);
            if !trait_name.is_empty() && !type_name.is_empty() {
                out.push(RawImpl { type_name, trait_name, line });
            }
        }
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
            if !matches!(n.kind(), "class_declaration" | "abstract_class_declaration") {
                return;
            }
            let Some(type_name) = field_text(n, "name", source) else {
                return;
            };
            for trait_name in class_bases(n, source) {
                out.push(RawImpl { type_name: type_name.clone(), trait_name, line });
            }
        }
        Lang::Python => {
            let Some(type_name) = field_text(n, "name", source) else {
                return;
            };
            for trait_name in python_bases(n, source) {
                out.push(RawImpl { type_name: type_name.clone(), trait_name, line });
            }
        }
        Lang::Go => {}
    }
}

fn rust_trait_node(n: Node) -> Option<Node> {
    if let Some(t) = n.child_by_field_name("trait") {
        return Some(t);
    }
    let type_node = n.child_by_field_name("type")?;
    for i in 0..n.named_child_count() {
        if let Some(c) = n.named_child(i as u32) {
            if c.id() == type_node.id() {
                break;
            }
            if matches!(
                c.kind(),
                "type_identifier" | "scoped_type_identifier" | "generic_type" | "qualified_type"
            ) {
                return Some(c);
            }
        }
    }
    None
}

fn class_bases(n: Node, source: &str) -> Vec<String> {
    let start = n.start_byte();
    let mut end = n.end_byte();
    if let Some(body) = n.child_by_field_name("body") {
        end = body.start_byte();
    } else if let Some(body) = find_direct_kind(n, "class_body") {
        end = body.start_byte();
    } else if let Some(rel) = source.get(start..end).and_then(|t| t.find('{')) {
        end = start + rel;
    }
    let header = source.get(start..end).unwrap_or("");
    let bytes = header.as_bytes();
    let mut out = Vec::new();
    let mut mode = 0u8;
    let mut angle = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' {
            angle += 1;
            i += 1;
            continue;
        }
        if b == b'>' {
            angle = angle.saturating_sub(1);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let s = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            if angle > 0 {
                continue;
            }
            let word = &header[s..i];
            match word {
                "extends" => mode = 1,
                "implements" => mode = 2,
                _ if mode == 1 || mode == 2 => {
                    out.push(word.to_string());
                    if mode == 1 {
                        mode = 3;
                    }
                }
                _ => {}
            }
            continue;
        }
        i += 1;
    }
    out
}

fn python_bases(n: Node, source: &str) -> Vec<String> {
    let Some(args) = n
        .child_by_field_name("superclasses")
        .or_else(|| find_direct_kind(n, "argument_list"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..args.named_child_count() {
        if let Some(arg) = args.named_child(i as u32) {
            let name = first_ident_text(arg, source);
            if !name.is_empty() {
                out.push(name);
            }
        }
    }
    out
}

fn find_direct_kind<'a>(n: Node<'a>, kind: &str) -> Option<Node<'a>> {
    for i in 0..n.named_child_count() {
        if let Some(c) = n.named_child(i as u32)
            && c.kind() == kind
        {
            return Some(c);
        }
    }
    None
}

fn first_ident_text(node: Node, source: &str) -> String {
    if node.kind() == "identifier" {
        return node_text(node, source);
    }
    if let Some(c) = node.named_child(0) {
        return first_ident_text(c, source);
    }
    String::new()
}

fn read_test(n: Node, source: &str, lang: Lang, out: &mut Vec<PendingTest>) {
    let start_line = n.start_position().row as u32 + 1;
    match lang {
        Lang::Rust => {
            if n.kind() == "function_item"
                && rust_has_test_attr(n, source)
                && let Some(name) = field_text(n, "name", source)
            {
                out.push(PendingTest { name, def_start: Some(n.start_byte()), start_line });
            }
        }
        Lang::Python => match n.kind() {
            "function_definition" => {
                if let Some(name) = field_text(n, "name", source)
                    && (name.starts_with("test_") || inside_test_class(n, source))
                {
                    out.push(PendingTest { name, def_start: Some(n.start_byte()), start_line });
                }
            }
            "class_definition" => {
                if let Some(name) = field_text(n, "name", source)
                    && name.starts_with("Test")
                {
                    out.push(PendingTest { name, def_start: Some(n.start_byte()), start_line });
                }
            }
            _ => {}
        },
        Lang::Go => {
            if n.kind() == "function_declaration"
                && let Some(name) = field_text(n, "name", source)
                && name.starts_with("Test")
            {
                out.push(PendingTest { name, def_start: Some(n.start_byte()), start_line });
            }
        }
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
            if n.kind() != "call_expression" {
                return;
            }
            let Some(func) = n.child_by_field_name("function") else {
                return;
            };
            if func.kind() != "identifier" {
                return;
            }
            let fname = node_text(func, source);
            if !matches!(fname.as_str(), "test" | "it" | "describe") {
                return;
            }
            let name = js_call_title(n, source).unwrap_or(fname);
            out.push(PendingTest { name, def_start: None, start_line });
        }
    }
}

fn js_call_title(n: Node, source: &str) -> Option<String> {
    let args = n.child_by_field_name("arguments")?;
    let first = args.named_child(0)?;
    Some(unquote(&node_text(first, source)))
}

fn rust_has_test_attr(n: Node, source: &str) -> bool {
    for i in 0..n.child_count() {
        if let Some(c) = n.child(i)
            && c.kind() == "attribute_item"
            && is_test_attr(&node_text(c, source))
        {
            return true;
        }
    }
    let mut prev = n.prev_named_sibling();
    while let Some(p) = prev {
        match p.kind() {
            "attribute_item" => {
                if is_test_attr(&node_text(p, source)) {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = p.prev_named_sibling();
    }
    false
}

fn is_test_attr(text: &str) -> bool {
    let s = text.trim();
    s == "#[test]" || (s.starts_with("#[") && s.contains("::test") && !s.contains("cfg"))
}

fn inside_test_class(n: Node, source: &str) -> bool {
    let mut p = n.parent();
    while let Some(pn) = p {
        if pn.kind() == "class_definition" {
            return field_text(pn, "name", source).is_some_and(|s| s.starts_with("Test"));
        }
        if pn.kind() == "module" {
            break;
        }
        p = pn.parent();
    }
    false
}

fn collect_python_type_uses(node: Node, source: &str, out: &mut Vec<PendingTypeUse>) {
    if node.kind() == "type" {
        collect_type_idents(node, source, out);
        return;
    }
    if let Some(t) = node.child_by_field_name("type") {
        collect_type_idents(t, source, out);
    }
    if let Some(t) = node.child_by_field_name("return_type") {
        collect_type_idents(t, source, out);
    }
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32) {
            collect_python_type_uses(c, source, out);
        }
    }
}

fn collect_type_idents(node: Node, source: &str, out: &mut Vec<PendingTypeUse>) {
    if node.kind() == "identifier" {
        out.push(PendingTypeUse {
            byte: node.start_byte(),
            name: node_text(node, source),
            line: node.start_position().row as u32 + 1,
        });
        return;
    }
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32) {
            collect_type_idents(c, source, out);
        }
    }
}

fn node_text(node: Node, source: &str) -> String {
    node.utf8_text(source.as_bytes()).unwrap_or("").to_string()
}

fn is_local(node: Node, lang: Lang) -> bool {
    let scopes: &[&str] = match lang {
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => &[
            "function_declaration",
            "generator_function_declaration",
            "function_expression",
            "generator_function",
            "arrow_function",
            "method_definition",
        ],
        Lang::Python => &["function_definition", "lambda"],
        Lang::Go => &["function_declaration", "method_declaration", "func_literal"],
        Lang::Rust => &["function_item", "closure_expression"],
    };
    let mut p = node.parent();
    while let Some(n) = p {
        if scopes.contains(&n.kind()) {
            return true;
        }
        p = n.parent();
    }
    false
}

fn inside_type(node: Node) -> bool {
    let mut p = node.parent();
    while let Some(n) = p {
        match n.kind() {
            "impl_item"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class_definition"
            | "interface_declaration" => return true,
            "function_item"
            | "function_declaration"
            | "function_definition"
            | "function_expression"
            | "arrow_function"
            | "method_declaration" => {
                return false;
            }
            _ => {}
        }
        p = n.parent();
    }
    false
}

fn qualified_of(node: Node, name: &str, lang: Lang, source: &str) -> String {
    if node.kind() == "method_declaration"
        && let Some(recv) = go_recv_type(node, source)
    {
        return format!("{recv}.{name}");
    }
    let mut parts = vec![name.to_string()];
    let mut p = node.parent();
    while let Some(n) = p {
        match n.kind() {
            "mod_item" => {
                if let Some(nm) = field_text(n, "name", source) {
                    parts.push(nm);
                }
            }
            "impl_item" => {
                if let Some(t) = impl_type_name(n, source) {
                    parts.push(t);
                }
            }
            "class_declaration"
            | "abstract_class_declaration"
            | "class_definition"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "interface_declaration" => {
                if let Some(nm) = field_text(n, "name", source) {
                    parts.push(nm);
                }
            }
            "source_file" | "program" | "module" => break,
            _ => {}
        }
        p = n.parent();
    }
    parts.reverse();
    parts.join(lang.qualifier())
}

fn field_text(node: Node, field: &str, source: &str) -> Option<String> {
    node.child_by_field_name(field)
        .map(|n| node_text(n, source))
        .filter(|s| !s.is_empty())
}

fn impl_type_name(node: Node, source: &str) -> Option<String> {
    let t = node.child_by_field_name("type")?;
    Some(strip_pointer(&type_ident(t, source)))
}

fn go_recv_type(node: Node, source: &str) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    find_type_ident(recv, source).map(|s| strip_pointer(&s))
}

fn type_ident(node: Node, source: &str) -> String {
    if node.kind() == "type_identifier" || node.kind() == "identifier" {
        return node_text(node, source);
    }
    if let Some(n) = node.child_by_field_name("type") {
        return type_ident(n, source);
    }
    if let Some(found) = find_type_ident(node, source) {
        return found;
    }
    node_text(node, source)
}

fn find_type_ident(node: Node, source: &str) -> Option<String> {
    if node.kind() == "type_identifier" {
        return Some(node_text(node, source));
    }
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32)
            && let Some(s) = find_type_ident(c, source)
        {
            return Some(s);
        }
    }
    None
}

fn strip_pointer(s: &str) -> String {
    s.trim().trim_start_matches('*').trim().to_string()
}

fn signature_of(node: Node, source: &str, kind: SymbolKind, lang: Lang) -> String {
    let start = node.start_byte();
    let end = cut_end(node, source, kind, lang);
    let slice = source.get(start..end).unwrap_or("");
    let mut text = collapse_ws(slice);
    while text.ends_with(['{', ':', '=', ';']) {
        text.pop();
        text = text.trim_end().to_string();
    }
    if text.chars().count() > MAX_SIG {
        text = text.chars().take(MAX_SIG).collect();
    }
    text
}

fn cut_end(node: Node, source: &str, kind: SymbolKind, lang: Lang) -> usize {
    if lang == Lang::Python
        && let Some(body) = node.child_by_field_name("body")
    {
        return body.start_byte();
    }
    if kind == SymbolKind::TypeAlias || kind == SymbolKind::Const {
        let slice = &source[node.start_byte()..node.end_byte()];
        if let Some(i) = slice.find('=') {
            return node.start_byte() + i;
        }
    }
    if let Some(body) = find_body(node, BODY_SEARCH_DEPTH) {
        return body.start_byte();
    }
    let slice = &source[node.start_byte()..node.end_byte()];
    if let Some(i) = slice.find('{') {
        return node.start_byte() + i;
    }
    node.end_byte()
}

fn find_body(node: Node, depth: i32) -> Option<Node> {
    if depth < 0 {
        return None;
    }
    if let Some(b) = node.child_by_field_name("body") {
        return Some(b);
    }
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32)
            && let Some(found) = find_body(c, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn is_exported(node: Node, name: &str, lang: Lang) -> bool {
    match lang {
        Lang::Rust => has_child_kind(node, "visibility_modifier"),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
            let mut p = node.parent();
            for _ in 0..3 {
                let Some(n) = p else { break };
                if n.kind() == "export_statement" {
                    return true;
                }
                p = n.parent();
            }
            false
        }
        Lang::Python => {
            // Top-level or class member whose name does not start with `_`.
            !name.starts_with('_') && !is_local(node, lang)
        }
        Lang::Go => name.chars().next().is_some_and(|c| c.is_uppercase()),
    }
}

fn has_child_kind(node: Node, kind: &str) -> bool {
    for i in 0..node.child_count() {
        if node.child(i).is_some_and(|c| c.kind() == kind) {
            return true;
        }
    }
    false
}

fn apply_named_exports(root: Node, source: &str, lang: Lang, symbols: &mut [RawSymbol]) {
    if !matches!(lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript) {
        return;
    }
    let mut names = Vec::new();
    collect_export_locals(root, source, &mut names);
    for s in symbols.iter_mut() {
        if names.iter().any(|n| n == &s.name) {
            s.exported = true;
        }
    }
}

fn collect_export_locals(node: Node, source: &str, names: &mut Vec<String>) {
    if node.kind() == "export_specifier" {
        let local = node
            .child_by_field_name("name")
            .map(|n| node_text(n, source));
        if let Some(n) = local {
            names.push(n);
        }
    }
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32) {
            collect_export_locals(c, source, names);
        }
    }
}

fn dedupe(symbols: Vec<RawSymbol>) -> Vec<RawSymbol> {
    let mut best: Vec<RawSymbol> = Vec::new();
    for s in symbols {
        if let Some(existing) = best
            .iter_mut()
            .find(|e| e.start_byte == s.start_byte && e.name == s.name)
        {
            if s.kind.priority() > existing.kind.priority() {
                *existing = s;
            }
        } else {
            best.push(s);
        }
    }
    best
}

fn enclosing_index(symbols: &[RawSymbol], byte: usize) -> Option<usize> {
    let mut found = None;
    let mut smallest = usize::MAX;
    for (i, s) in symbols.iter().enumerate() {
        if byte >= s.start_byte && byte < s.end_byte {
            let span = s.end_byte - s.start_byte;
            if span < smallest {
                smallest = span;
                found = Some(i);
            }
        }
    }
    found
}

fn read_import(node: Node, source: &str, lang: Lang) -> Vec<RawImport> {
    match lang {
        Lang::Rust => rust_imports(node, source),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => js_imports(node, source),
        Lang::Python => python_imports(node, source),
        Lang::Go => go_imports(node, source),
    }
}

fn js_imports(node: Node, source: &str) -> Vec<RawImport> {
    let source_mod = node
        .child_by_field_name("source")
        .map(|n| unquote(&node_text(n, source)))
        .unwrap_or_default();
    let mut names = Vec::new();
    collect_js_import_names(node, source, &mut names);
    vec![RawImport {
        source: source_mod,
        names,
    }]
}

fn collect_js_import_names(node: Node, source: &str, names: &mut Vec<(String, String)>) {
    match node.kind() {
        "import_specifier" => {
            let imported = node
                .child_by_field_name("name")
                .map(|n| node_text(n, source))
                .unwrap_or_default();
            let local = node
                .child_by_field_name("alias")
                .map(|n| node_text(n, source))
                .unwrap_or_else(|| imported.clone());
            if !imported.is_empty() {
                names.push((imported, local));
            }
            return;
        }
        "namespace_import" => {
            let local = field_text(node, "name", source)
                .or_else(|| last_ident(node, source))
                .unwrap_or_else(|| "*".into());
            names.push(("*".into(), local));
            return;
        }
        "identifier" if node.parent().is_some_and(|p| p.kind() == "import_clause") => {
            let t = node_text(node, source);
            names.push(("default".into(), t));
            return;
        }
        _ => {}
    }
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32) {
            collect_js_import_names(c, source, names);
        }
    }
}

fn last_ident(node: Node, source: &str) -> Option<String> {
    if node.kind() == "identifier" {
        return Some(node_text(node, source));
    }
    let mut found = None;
    for i in 0..node.named_child_count() {
        if let Some(c) = node.named_child(i as u32) {
            found = last_ident(c, source).or(found);
        }
    }
    found
}

fn python_imports(node: Node, source: &str) -> Vec<RawImport> {
    match node.kind() {
        "import_from_statement" => {
            let mut dots = 0u32;
            let mut module = String::new();
            let mut names = Vec::new();
            for i in 0..node.child_count() {
                let Some(c) = node.child(i) else {
                    continue;
                };
                match c.kind() {
                    "relative_import" | "import_prefix" | "relative_import_prefix" => {
                        dots += node_text(c, source).chars().filter(|&ch| ch == '.').count() as u32;
                    }
                    "dotted_name"
                        if module.is_empty()
                            && c.parent()
                                .is_some_and(|p| p.kind() == "import_from_statement")
                            && names.is_empty() =>
                    {
                        // first dotted_name is the module if it is the module_name field
                        if module.is_empty()
                            && (node
                                .child_by_field_name("module_name")
                                .is_some_and(|m| m.id() == c.id())
                                || names.is_empty())
                        {
                            module = node_text(c, source);
                        }
                    }
                    "aliased_import" => {
                        let n = field_text(c, "name", source).unwrap_or_default();
                        let a = field_text(c, "alias", source).unwrap_or_else(|| n.clone());
                        names.push((n, a));
                    }
                    "wildcard_import" => names.push(("*".into(), "*".into())),
                    "dotted_name" => {
                        let n = node_text(c, source);
                        if node
                            .child_by_field_name("module_name")
                            .is_some_and(|m| m.id() == c.id())
                        {
                            module = n;
                        } else if n != module {
                            names.push((n.clone(), n));
                        }
                    }
                    "." => dots += 1,
                    _ => {}
                }
            }
            if let Some(m) = node.child_by_field_name("module_name") {
                module = node_text(m, source);
            }
            let source_mod = if module.starts_with('.') {
                module
            } else {
                format!("{}{module}", ".".repeat(dots as usize))
            };
            if names.is_empty() {
                // `from x import y` where y is a bare dotted_name already pushed
            }
            vec![RawImport {
                source: source_mod,
                names,
            }]
        }
        "import_statement" => {
            let mut out = Vec::new();
            for i in 0..node.named_child_count() {
                let Some(c) = node.named_child(i as u32) else {
                    continue;
                };
                match c.kind() {
                    "dotted_name" => {
                        let n = node_text(c, source);
                        out.push(RawImport {
                            source: n.clone(),
                            names: vec![(n.clone(), n.split('.').next().unwrap_or(&n).to_string())],
                        });
                    }
                    "aliased_import" => {
                        let n = field_text(c, "name", source).unwrap_or_default();
                        let a = field_text(c, "alias", source).unwrap_or_else(|| n.clone());
                        out.push(RawImport {
                            source: n.clone(),
                            names: vec![(n, a)],
                        });
                    }
                    _ => {}
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn go_imports(node: Node, source: &str) -> Vec<RawImport> {
    let path = node
        .child_by_field_name("path")
        .map(|n| unquote(&node_text(n, source)))
        .unwrap_or_else(|| unquote(&node_text(node, source)));
    let local = node
        .child_by_field_name("name")
        .map(|n| node_text(n, source))
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_string());
    vec![RawImport {
        source: path,
        names: vec![(local.clone(), local)],
    }]
}

fn rust_imports(node: Node, source: &str) -> Vec<RawImport> {
    let mut out = Vec::new();
    if let Some(arg) = node.child_by_field_name("argument") {
        walk_use(arg, source, String::new(), &mut out);
    } else {
        for i in 0..node.named_child_count() {
            if let Some(c) = node.named_child(i as u32) {
                walk_use(c, source, String::new(), &mut out);
            }
        }
    }
    out
}

fn walk_use(node: Node, source: &str, prefix: String, out: &mut Vec<RawImport>) {
    match node.kind() {
        "use_as_clause" => {
            let path = field_text(node, "path", source).unwrap_or_else(|| {
                node.named_child(0)
                    .map(|n| node_text(n, source))
                    .unwrap_or_default()
            });
            let alias = field_text(node, "alias", source)
                .or_else(|| last_ident(node, source))
                .unwrap_or_else(|| last_seg(&path).to_string());
            let full = join_path(&prefix, &path);
            let imported = last_seg(&full).to_string();
            let source_mod = parent_path(&full);
            out.push(RawImport {
                source: source_mod,
                names: vec![(imported, alias)],
            });
        }
        "use_wildcard" | "use_wildcard_clause" => {
            let path = if prefix.is_empty() {
                node.named_child(0)
                    .map(|n| node_text(n, source))
                    .unwrap_or_default()
            } else {
                prefix.clone()
            };
            out.push(RawImport {
                source: path,
                names: vec![("*".into(), "*".into())],
            });
        }
        "use_list" => {
            for i in 0..node.named_child_count() {
                if let Some(c) = node.named_child(i as u32) {
                    walk_use(c, source, prefix.clone(), out);
                }
            }
        }
        "scoped_use_list" => {
            let path = field_text(node, "path", source).unwrap_or_default();
            let next = join_path(&prefix, &path);
            if let Some(list) = node.child_by_field_name("list") {
                walk_use(list, source, next, out);
            } else {
                for i in 0..node.named_child_count() {
                    if let Some(c) = node.named_child(i as u32)
                        && c.kind() == "use_list"
                    {
                        walk_use(c, source, next.clone(), out);
                    }
                }
            }
        }
        "scoped_identifier" | "identifier" | "crate" | "self" | "super" | "metavariable" => {
            let path = node_text(node, source);
            let full = join_path(&prefix, &path);
            let imported = last_seg(&full).to_string();
            out.push(RawImport {
                source: parent_path(&full),
                names: vec![(imported.clone(), imported)],
            });
        }
        "visibility_modifier" => {}
        _ => {
            for i in 0..node.named_child_count() {
                if let Some(c) = node.named_child(i as u32) {
                    walk_use(c, source, prefix.clone(), out);
                }
            }
        }
    }
}

fn join_path(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        path.to_string()
    } else if path.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}::{path}")
    }
}

fn last_seg(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

fn parent_path(path: &str) -> String {
    match path.rsplit_once("::") {
        Some((p, _)) => p.to_string(),
        None => path.to_string(),
    }
}

fn unquote(s: &str) -> String {
    s.trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::{Lang, extract};

    #[test]
    fn index_extracts_a_rust_function() {
        let r = extract("pub fn add() {}\n", Lang::Rust);
        assert_eq!(r.error, None, "parse error");
        assert_eq!(
            r.facts
                .symbols
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["add"]
        );
    }

    #[test]
    fn index_extracts_a_ts_function() {
        let r = extract("export function login() {}\n", Lang::TypeScript);
        assert_eq!(r.error, None, "parse error");
        assert!(
            r.facts.symbols.iter().any(|s| s.name == "login"),
            "{:?}",
            r.facts
                .symbols
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        );
    }
}
