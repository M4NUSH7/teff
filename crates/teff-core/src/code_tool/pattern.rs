use std::path::Path;

use crate::index::{CodeIndex, Lang, walker};
use crate::srule::RuleSet;
use crate::structural::{Captures, Pattern, Tree, expand, find_all};
use crate::tokens;

pub(crate) struct PatternArgs {
    pub pattern: Option<String>,
    pub rule: Option<String>,
    pub lang: Option<Lang>,
    pub path: Option<String>,
    pub limit: usize,
    pub budget: usize,
    pub fix: Option<String>,
}

pub(crate) struct Output {
    pub text: String,
    pub raw_bytes: usize,
}

#[allow(dead_code)]
// [SOT:code:pattern] Structural search is read-only, bounded and independent of the code index.
pub(crate) fn run(
    args: &PatternArgs,
    root: &Path,
    index: Option<&CodeIndex>,
) -> Result<Output, String> {
    run_with_cancel(args, root, index, || false)
}

pub(crate) fn run_with_cancel(
    args: &PatternArgs,
    root: &Path,
    index: Option<&CodeIndex>,
    cancelled: impl Fn() -> bool,
) -> Result<Output, String> {
    if args.pattern.is_some() == args.rule.is_some() {
        return Err("pattern needs `pattern` or `rule`".into());
    }
    let scope = args.path.as_ref().map(|p| root.join(p));
    let scope = scope
        .map(std::fs::canonicalize)
        .transpose()
        .map_err(|e| format!("pattern path: {e}"))?;
    let inferred = scope
        .as_ref()
        .filter(|p| p.is_file())
        .and_then(|p| Lang::from_path(&p.to_string_lossy()));
    let lang = args.lang.or(inferred);
    let rules = args
        .rule
        .as_deref()
        .map(RuleSet::from_str)
        .transpose()
        .map_err(|e| format!("bad rule: {e}"))?;
    let rule = if let Some(rules) = &rules {
        let ids = rules.ids();
        if ids.len() != 1 {
            return Err("pattern needs one TOML rule".into());
        }
        rules.get(ids[0])
    } else {
        None
    };
    let languages = match (lang, rule) {
        (Some(lang), _) => vec![lang],
        (None, Some(rule)) => rule.languages.clone(),
        _ => return Err("pattern needs `lang` when path is a folder or absent".into()),
    };
    let pattern = args
        .pattern
        .as_deref()
        .map(|src| {
            Pattern::parse(src, languages[0]).map_err(|e| {
                format!(
                    "bad pattern: {e} ({})",
                    src.chars().take(60).collect::<String>()
                )
            })
        })
        .transpose()?;
    let root = std::fs::canonicalize(root).map_err(|e| format!("pattern root: {e}"))?;
    let mut files = Vec::new();
    let mut skipped = 0;
    for entry in walker(&root).build().take(100_000) {
        if cancelled() {
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        if !entry.file_type().is_some_and(|t| t.is_file())
            || scope.as_ref().is_some_and(|p| !entry.path().starts_with(p))
        {
            continue;
        }
        let Some(lang) = Lang::from_path(&entry.path().to_string_lossy()) else {
            continue;
        };
        if languages.contains(&lang) {
            files.push((entry.into_path(), lang));
            if files.len() == 2_000 {
                break;
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut groups = Vec::new();
    let (mut scanned, mut total, mut raw_bytes) = (0, 0usize, 0usize);
    let mut saturated = false;
    let limit = args.limit.clamp(1, super::ops::MAX_LIMIT);
    let budget = args
        .budget
        .clamp(super::ops::MIN_BUDGET, super::ops::MAX_BUDGET);
    let mut retained = 0;
    let mut was_cancelled = cancelled();
    for (path, lang) in files {
        if cancelled() {
            was_cancelled = true;
            break;
        }
        if std::fs::metadata(&path).map_or(true, |m| m.len() > 1024 * 1024) {
            skipped += 1;
            continue;
        }
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let tree = match Tree::parse(&source, lang) {
            Ok(tree) if tree.root().valid() => tree,
            _ => {
                skipped += 1;
                continue;
            }
        };
        scanned += 1;
        let mut matches = if let Some(pattern) = &pattern {
            find_all(pattern, &tree, 1_000)
        } else if let Some(rule) = rule {
            crate::srule::eval_rule(rule, &tree)
        } else {
            Vec::new()
        };
        matches.sort_by_key(|m| (m.node.start_line(), m.node.byte_range().start, m.end_byte));
        if pattern.is_some() && matches.len() == 1_000 {
            saturated = true;
        }
        total = total.saturating_add(matches.len());
        let file = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let indexed = index.is_some_and(|i| i.is_indexed(&file).unwrap_or(false));
        let mut lines = Vec::new();
        for matched in &matches {
            let line = matched.node.start_line();
            let text = &source[matched.node.byte_range().start..matched.end_byte];
            raw_bytes = raw_bytes.saturating_add(format!("{file}:{line}: ").len() + text.len() + 1);
            if retained >= limit {
                continue;
            }
            let symbol = if indexed {
                index
                    .and_then(|i| i.symbol_at(&file, line).ok().flatten())
                    .map(|s| s.signature.split_whitespace().collect::<Vec<_>>().join(" "))
            } else {
                None
            };
            let captures = captures(&matched.captures);
            let mut rendered = format!(
                "  {line}  {}  {}",
                symbol.as_deref().unwrap_or("-"),
                first_line(text, 120)
            );
            if !captures.is_empty() {
                rendered.push_str(&format!("  {captures}"));
            }
            if let Some(fix) = args
                .fix
                .as_deref()
                .or_else(|| rule.and_then(|r| r.fix.as_deref()))
            {
                let replacement = expand(fix, &matched.captures).map_err(|e| e.to_string())?;
                rendered.push_str(&format!("\n  -> {}", first_line(&replacement, 120)));
            }
            lines.push(rendered);
            retained += 1;
        }
        if !matches.is_empty() {
            groups.push((file, matches.len(), lines));
        }
    }
    was_cancelled |= cancelled();
    if total == 0 {
        let mut text = format!("no matches in {scanned} files scanned");
        if skipped > 0 {
            text.push_str(&format!("; {skipped} skipped"));
        }
        if was_cancelled {
            text.push_str("; cancelled");
        }
        return Ok(Output { text, raw_bytes });
    }
    let mut text = String::new();
    let mut shown = 0;
    let mut cut = false;
    for (file, count, lines) in &groups {
        for (n, line) in lines.iter().enumerate() {
            let mut next = text.clone();
            if n == 0 {
                if !next.is_empty() {
                    next.push('\n');
                }
                let count = if pattern.is_some() && *count == 1_000 {
                    "1000+".into()
                } else {
                    count.to_string()
                };
                next.push_str(&format!("{file} ({count})"));
            }
            next.push('\n');
            next.push_str(line);
            if tokens::count(&next) > budget {
                cut = true;
                break;
            }
            text = next;
            shown += 1;
        }
        if cut {
            break;
        }
    }
    let count = if total > 1_000 || saturated {
        "1000+".into()
    } else {
        total.to_string()
    };
    let mut trailer = format!("[{shown} of {count} matches in {} files", groups.len());
    if skipped > 0 {
        trailer.push_str(&format!("; {skipped} skipped"));
    }
    if shown < total || saturated {
        trailer.push_str("; narrow with path or raise limit");
    }
    if was_cancelled {
        trailer.push_str("; cancelled");
    }
    trailer.push(']');
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&trailer);
    Ok(Output { text, raw_bytes })
}

fn first_line(text: &str, limit: usize) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(limit)
        .collect()
}

fn captures(captures: &Captures<'_>) -> String {
    captures
        .names()
        .into_iter()
        .map(|name| {
            let text = if let Some(single) = captures.single(&name) {
                capture_text(single.node.text())
            } else {
                let values = captures.multi(&name).unwrap_or_default();
                let mut items = values
                    .iter()
                    .take(5)
                    .map(|c| capture_text(c.node.text()))
                    .collect::<Vec<_>>();
                if values.len() > 5 {
                    items.push("...".into());
                }
                format!("[{}]", items.join(", "))
            };
            format!("{name}={text}")
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn capture_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(40)
        .collect()
}
