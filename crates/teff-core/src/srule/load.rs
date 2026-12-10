use std::{collections::BTreeSet, path::Path};

use regex::RegexBuilder;

use super::model::{CompiledPattern, Expr, Languages, RawExpr, RawRule, Relation, Rule, RuleSet};
use crate::{index::Lang, structural::Pattern};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{path}: {rule_id:?}: {error}")]
pub struct LoadIssue {
    pub path: String,
    pub rule_id: Option<String>,
    pub error: String,
}

impl RuleSet {
    // [SOT:srule:load] TOML input is fully validated before rules enter a set.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(src: &str) -> Result<RuleSet, LoadIssue> {
        let issue = |rule_id, error| LoadIssue {
            path: String::new(),
            rule_id,
            error,
        };
        let value: toml::Value = toml::from_str(src).map_err(|e| issue(None, e.to_string()))?;
        let values = if let Some(rules) = value.get("rules") {
            if value.as_table().is_none_or(|table| table.len() != 1) {
                return Err(issue(None, "unknown key beside rules".into()));
            }
            rules
                .as_array()
                .ok_or_else(|| issue(None, "rules must be an array".into()))?
                .clone()
        } else {
            vec![value]
        };
        let mut set = RuleSet::default();
        for value in values {
            let id = value
                .get("id")
                .and_then(toml::Value::as_str)
                .map(str::to_owned);
            let raw: RawRule = value
                .try_into()
                .map_err(|e: toml::de::Error| issue(id.clone(), e.to_string()))?;
            let rule = compile(raw).map_err(|error| issue(id.clone(), error))?;
            if set.0.contains_key(&rule.id) {
                return Err(issue(id, "duplicate id".into()));
            }
            set.0.insert(rule.id.clone(), rule);
        }
        Ok(set)
    }
}

fn compile(raw: RawRule) -> Result<Rule, String> {
    if raw.id.is_empty()
        || !raw
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("id must be nonempty and contain only [a-z0-9-]".into());
    }
    let names = match raw.language {
        Languages::One(name) => vec![name],
        Languages::Many(names) => names,
    };
    if names.is_empty() {
        return Err("language must not be empty".into());
    }
    let mut languages = Vec::new();
    for name in names {
        let lang = Lang::from_str(&name).ok_or_else(|| format!("unknown language {name}"))?;
        if !languages.contains(&lang) {
            languages.push(lang);
        }
    }
    let has_positive = positive(&raw.rule);
    let mut vars = BTreeSet::new();
    let expression = compile_expr(raw.rule, &languages, &mut vars, true, 0)?;
    if !has_positive {
        return Err("rule has no positive atom (pattern, kind or regex)".into());
    }
    for template in std::iter::once(raw.message.as_str()).chain(raw.fix.as_deref()) {
        for name in template_vars(template) {
            if !vars.contains(&name) {
                return Err(format!(
                    "template metavariable {name} absent from positive patterns"
                ));
            }
        }
    }
    let mut constraints = std::collections::BTreeMap::new();
    for (name, expression) in raw.constraints {
        if !vars.contains(&name) {
            return Err(format!(
                "constraint metavariable {name} absent from positive patterns"
            ));
        }
        constraints.insert(
            name,
            compile_expr(expression, &languages, &mut BTreeSet::new(), true, 0)?,
        );
    }
    Ok(Rule {
        id: raw.id,
        languages,
        severity: raw.severity,
        message: raw.message,
        note: raw.note,
        fix: raw.fix,
        expression,
        constraints,
    })
}

fn positive(raw: &RawExpr) -> bool {
    raw.pattern.is_some()
        || raw.kind.is_some()
        || raw.regex.is_some()
        || raw
            .all
            .as_ref()
            .is_some_and(|items| items.iter().any(positive))
        || raw
            .any
            .as_ref()
            .is_some_and(|items| items.iter().any(positive))
}

fn compile_expr(
    raw: RawExpr,
    languages: &[Lang],
    vars: &mut BTreeSet<String>,
    bind: bool,
    depth: usize,
) -> Result<Expr, String> {
    if depth >= 128 {
        return Err("rule nesting exceeds 128".into());
    }
    let pattern = raw
        .pattern
        .map(|src| {
            let mut patterns = Vec::new();
            for &lang in languages {
                let pattern = Pattern::parse(&src, lang)
                    .map_err(|e| format!("pattern for {}: {e}", lang.as_str()))?;
                if bind {
                    vars.extend(pattern.metavars().iter().cloned());
                }
                patterns.push(pattern);
            }
            let trimmed = src.trim();
            let wildcard = trimmed == "$_"
                || template_vars(trimmed)
                    .iter()
                    .any(|name| trimmed == format!("${name}"));
            Ok::<_, String>(CompiledPattern { patterns, wildcard })
        })
        .transpose()?;
    let regex = raw
        .regex
        .map(|src| {
            RegexBuilder::new(&src)
                .size_limit(100 * 1024)
                .build()
                .map_err(|e| format!("regex: {e}"))
        })
        .transpose()?;
    let mut list = |items: Vec<RawExpr>| -> Result<Vec<Expr>, String> {
        if items.is_empty() {
            return Err("all/any must not be empty".into());
        }
        items
            .into_iter()
            .map(|item| compile_expr(item, languages, vars, bind, depth + 1))
            .collect()
    };
    let all = raw.all.map(&mut list).transpose()?.unwrap_or_default();
    let any = raw.any.map(&mut list).transpose()?;
    let not = raw
        .not
        .map(|item| compile_expr(*item, languages, vars, false, depth + 1).map(Box::new))
        .transpose()?;
    let inside = raw
        .inside
        .map(|table| compile_relation(table, languages, vars, bind, depth + 1))
        .transpose()?;
    let has = raw
        .has
        .map(|table| compile_relation(table, languages, vars, bind, depth + 1))
        .transpose()?;
    Ok(Expr {
        pattern,
        kind: raw.kind,
        regex,
        all,
        any,
        not,
        inside,
        has,
    })
}

fn compile_relation(
    mut table: toml::Table,
    languages: &[Lang],
    vars: &mut BTreeSet<String>,
    bind: bool,
    depth: usize,
) -> Result<Relation, String> {
    let neighbor = match table.remove("stop_by") {
        None => false,
        Some(toml::Value::String(value)) if value == "end" => false,
        Some(toml::Value::String(value)) if value == "neighbor" => true,
        _ => return Err("stop_by must be end or neighbor".into()),
    };
    let raw: RawExpr = toml::Value::Table(table)
        .try_into()
        .map_err(|e: toml::de::Error| e.to_string())?;
    Ok(Relation {
        expression: Box::new(compile_expr(raw, languages, vars, bind, depth)?),
        neighbor,
    })
}

fn template_vars(template: &str) -> Vec<String> {
    let bytes = template.as_bytes();
    let mut vars = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        let start = if bytes[i..].starts_with(b"$$$") {
            i + 3
        } else if bytes[i..].starts_with(b"$$") {
            i += 2;
            continue;
        } else {
            i + 1
        };
        i = start;
        if i < bytes.len() && (bytes[i].is_ascii_uppercase() || bytes[i] == b'_') {
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_uppercase() || bytes[i].is_ascii_digit() || bytes[i] == b'_')
            {
                i += 1;
            }
            vars.push(template[start..i].to_owned());
        }
    }
    vars
}

pub fn load_dir(dir: &Path) -> (RuleSet, Vec<LoadIssue>) {
    let mut set = RuleSet::default();
    let mut issues = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (set, issues),
        Err(e) => {
            return (
                set,
                vec![LoadIssue {
                    path: dir.display().to_string(),
                    rule_id: None,
                    error: e.to_string(),
                }],
            );
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(e) => issues.push(LoadIssue {
                path: dir.display().to_string(),
                rule_id: None,
                error: e.to_string(),
            }),
        }
    }
    paths.sort();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(extension.as_str(), "yaml" | "yml") {
            issues.push(LoadIssue {
                path: path.display().to_string(),
                rule_id: None,
                error: "YAML rules are unsupported; use TOML".into(),
            });
            continue;
        }
        if extension != "toml" {
            continue;
        }
        let loaded = std::fs::read_to_string(&path)
            .map_err(|e| LoadIssue {
                path: String::new(),
                rule_id: None,
                error: e.to_string(),
            })
            .and_then(|src| RuleSet::from_str(&src));
        match loaded {
            Ok(rules) => {
                if let Some(id) = rules.0.keys().find(|id| set.0.contains_key(*id)) {
                    issues.push(LoadIssue {
                        path: path.display().to_string(),
                        rule_id: Some(id.clone()),
                        error: "duplicate id".into(),
                    });
                } else {
                    set = set.overlay(rules);
                }
            }
            Err(mut issue) => {
                issue.path = path.display().to_string();
                issues.push(issue);
            }
        }
    }
    (set, issues)
}

pub fn discover(
    project: &Path,
    home: &Path,
    project_trusted: bool,
    base: RuleSet,
) -> (RuleSet, Vec<LoadIssue>) {
    let (home_rules, mut issues) = load_dir(&home.join("rules"));
    let mut rules = base.overlay(home_rules);
    if project_trusted {
        let (project_rules, project_issues) = load_dir(&project.join(".teff/rules"));
        rules = rules.overlay(project_rules);
        issues.extend(project_issues);
    }
    (rules, issues)
}
