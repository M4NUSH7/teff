use super::{Budget, MAX_SOURCE, StructError, grammar, ignored};
use crate::index::Lang;
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Debug)]
pub(super) struct Metavar {
    pub name: String,
    pub multi: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PatternNode {
    pub kind: &'static str,
    pub text: String,
    pub meta: Option<Metavar>,
    pub children: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct Pattern {
    lang: Lang,
    pub(super) nodes: Vec<PatternNode>,
    pub(super) run: bool,
    metavars: Vec<String>,
}

impl Pattern {
    // [SOT:structural:pattern] Rewrite metavariables, select the syntax root and validate sibling sequences.
    pub fn parse(src: &str, lang: Lang) -> Result<Pattern, StructError> {
        if src.len() > MAX_SOURCE {
            return Err(StructError::TooLarge);
        }
        let src = src.trim();
        if src.is_empty() {
            return Err(StructError::PatternEmpty);
        }
        let (rewritten, sentinels) = rewrite(src, lang)?;
        let bad_pattern = || {
            StructError::BadPattern(format!(
                "does not parse as {}: {}",
                lang.as_str(),
                src.chars().take(60).collect::<String>()
            ))
        };
        let mut source = rewritten;
        let mut tree = grammar::parse(&source, lang)?;
        let mut span = 0..source.len();
        if tree.root_node().has_error() {
            let (prefix, suffix) = match lang {
                Lang::Rust => ("fn __teff_pattern__() {\n", "\n}"),
                Lang::Go => ("package pattern\nfunc __teff_pattern__() {\n", "\n}\n"),
                _ => return Err(bad_pattern()),
            };
            span = prefix.len()..prefix.len() + source.len();
            source = format!("{prefix}{source}{suffix}");
            tree = grammar::parse(&source, lang)?;
            if tree.root_node().has_error() {
                return Err(bad_pattern());
            }
        }
        let mut budget = Budget::new();
        let mut root = tree.root_node();
        for _ in 0..super::VISIT_BUDGET {
            if !budget.spend(root.child_count() as usize + 1) {
                return Err(bad_pattern());
            }
            let child = (0..root.child_count())
                .filter_map(|i| root.child(i))
                .find(|child| child.start_byte() <= span.start && child.end_byte() >= span.end);
            match child {
                Some(child) => root = child,
                None => break,
            }
        }
        let exact = source[root.byte_range()].trim() == source[span.clone()].trim();
        let mut selected = if exact {
            vec![root]
        } else {
            (0..root.named_child_count())
                .filter_map(|i| root.named_child(i as u32))
                .filter(|node| {
                    node.start_byte() >= span.start
                        && node.end_byte() <= span.end
                        && !ignored(*node)
                })
                .collect::<Vec<_>>()
        };
        if selected.is_empty() {
            return Err(bad_pattern());
        }
        let file_root = matches!(
            root.kind(),
            "program" | "source_file" | "module" | "statement_list"
        );
        let run = selected.len() > 1 || (exact && file_root && root.named_child_count() > 1);
        if run && exact {
            selected = (0..root.named_child_count())
                .filter_map(|i| root.named_child(i as u32))
                .filter(|node| !ignored(*node))
                .collect();
        }
        let mut nodes = Vec::new();
        if run {
            nodes.push(PatternNode {
                kind: grammar::kind(tree.root_node().kind()),
                text: String::new(),
                meta: None,
                children: Vec::new(),
            });
        }
        let mut pending = selected
            .into_iter()
            .rev()
            .map(|node| (node, run.then_some(0), false))
            .collect::<Vec<_>>();
        let mut names = BTreeSet::new();
        for _ in 0..super::VISIT_BUDGET {
            let Some((node, parent, protected)) = pending.pop() else {
                break;
            };
            if !budget.spend(node.child_count() as usize + 1) {
                return Err(bad_pattern());
            }
            if node.is_error() || node.is_missing() {
                return Err(bad_pattern());
            }
            if ignored(node) {
                continue;
            }
            let protected = protected || literal(node.kind());
            let text = &source[node.byte_range()];
            let meta = if protected {
                None
            } else {
                sentinels.get(text).cloned()
            };
            if let Some(meta) = &meta
                && meta.name != "_"
            {
                names.insert(meta.name.clone());
            }
            let index = nodes.len();
            nodes.push(PatternNode {
                kind: grammar::kind(node.kind()),
                text: if node.child_count() == 0 {
                    text.to_owned()
                } else {
                    String::new()
                },
                meta: meta.clone(),
                children: Vec::new(),
            });
            if let Some(parent) = parent {
                nodes[parent].children.push(index);
            }
            if meta.is_none() {
                for i in (0..node.child_count()).rev() {
                    if let Some(child) = node.child(i) {
                        pending.push((child, Some(index), protected));
                    }
                }
            }
        }
        if !pending.is_empty() || nodes.is_empty() || run && nodes[0].children.is_empty() {
            return Err(bad_pattern());
        }
        for node in &nodes {
            if node
                .children
                .iter()
                .filter(|i| nodes[**i].meta.as_ref().is_some_and(|m| m.multi))
                .count()
                > 1
            {
                return Err(StructError::BadPattern(
                    "two sequence metavariables in one list".to_owned(),
                ));
            }
        }
        Ok(Self {
            lang,
            nodes,
            run,
            metavars: names.into_iter().collect(),
        })
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }
    pub fn metavars(&self) -> &[String] {
        &self.metavars
    }
    pub fn root_kind(&self) -> &str {
        self.nodes[0].kind
    }
    pub(super) fn wildcard(&self) -> bool {
        self.nodes[0].meta.is_some()
    }
}

pub(super) fn metavar_at(source: &str, offset: usize) -> Option<(usize, Metavar)> {
    let bytes = source.as_bytes();
    if bytes.get(offset) != Some(&b'$') {
        return None;
    }
    let multi = source[offset..].starts_with("$$$");
    let start = offset + if multi { 3 } else { 1 };
    let first = bytes.get(start).copied();
    if !first.is_some_and(|ch| ch.is_ascii_uppercase() || ch == b'_') {
        return multi.then(|| {
            (
                start,
                Metavar {
                    name: "_".to_owned(),
                    multi: true,
                },
            )
        });
    }
    let end = bytes[start..]
        .iter()
        .position(|ch| !(ch.is_ascii_uppercase() || ch.is_ascii_digit() || *ch == b'_'))
        .map_or(bytes.len(), |length| start + length);
    Some((
        end,
        Metavar {
            name: source[start..end].to_owned(),
            multi,
        },
    ))
}

fn literal(kind: &str) -> bool {
    kind.contains("string")
        || matches!(kind, "char_literal" | "character_literal")
        || kind.contains("comment")
}

fn rewrite(src: &str, lang: Lang) -> Result<(String, HashMap<String, Metavar>), StructError> {
    let original = grammar::parse(src, lang)?;
    let mut protected = Vec::new();
    let mut pending = vec![original.root_node()];
    let mut budget = Budget::new();
    for _ in 0..super::VISIT_BUDGET {
        let Some(node) = pending.pop() else {
            break;
        };
        if !budget.spend(node.child_count() as usize + 1) {
            return Err(StructError::TooLarge);
        }
        if literal(node.kind()) {
            protected.push(node.byte_range());
            continue;
        }
        for i in (0..node.child_count()).rev() {
            if let Some(child) = node.child(i) {
                pending.push(child);
            }
        }
    }
    let mut ranges = protected.into_iter().peekable();
    let mut rewritten = String::new();
    let mut sentinels = HashMap::new();
    let mut offset = 0;
    for _ in 0..src.len() {
        if offset >= src.len() {
            break;
        }
        if ranges.peek().is_some_and(|range| range.start == offset) {
            let range = ranges.next().expect("peeked range");
            rewritten.push_str(&src[range.clone()]);
            offset = range.end;
        } else if let Some((end, meta)) = metavar_at(src, offset) {
            let sentinel = format!(
                "__TEFF_{}_{}__",
                if meta.multi { "M" } else { "S" },
                meta.name
            );
            rewritten.push_str(&sentinel);
            sentinels.insert(sentinel, meta);
            offset = end;
        } else {
            let ch = src[offset..].chars().next().expect("nonempty suffix");
            rewritten.push(ch);
            offset += ch.len_utf8();
        }
    }
    Ok((rewritten, sentinels))
}
