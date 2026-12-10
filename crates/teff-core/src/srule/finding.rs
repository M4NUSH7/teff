use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{RuleSet, Severity, eval_rule};
use crate::{
    index::Lang,
    structural::{Captures, Tree, expand},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub rule_id: String,
    pub severity: Severity,
    pub message: String,
    pub path: String,
    pub line: u32,
    pub end_line: u32,
    pub col: u32,
    pub text: String,
    pub captures: BTreeMap<String, String>,
    pub fix: Option<String>,
}

pub fn scan_source(rules: &RuleSet, path: &str, source: &str, lang: Lang) -> Vec<Finding> {
    let Ok(tree) = Tree::parse(source, lang) else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    let mut seen = BTreeSet::new();
    for rule in rules.for_lang(lang) {
        for matched in eval_rule(rule, &tree) {
            let node = matched.node;
            if !seen.insert((rule.id.as_str(), node.start_line(), node.start_col())) {
                continue;
            }
            let captures = matched
                .captures
                .names()
                .into_iter()
                .map(|name| {
                    let text = if let Some(capture) = matched.captures.single(&name) {
                        capture.node.text().to_owned()
                    } else {
                        matched
                            .captures
                            .multi(&name)
                            .unwrap_or_default()
                            .iter()
                            .map(|capture| capture.node.text())
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    (name, text)
                })
                .collect();
            let text = &source[node.byte_range().start..matched.end_byte];
            let end_line = node.start_line() + text.bytes().filter(|&b| b == b'\n').count() as u32;
            findings.push(Finding {
                rule_id: rule.id.clone(),
                severity: rule.severity,
                message: render(&rule.message, &matched.captures),
                path: path.into(),
                line: node.start_line(),
                end_line,
                col: node.start_col(),
                text: text
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect(),
                captures,
                fix: rule.fix.as_ref().map(|fix| render(fix, &matched.captures)),
            });
        }
    }
    findings.sort_by(|a, b| (a.line, &a.rule_id, a.col).cmp(&(b.line, &b.rule_id, b.col)));
    findings
}

fn render(template: &str, captures: &Captures<'_>) -> String {
    expand(template, captures).unwrap_or_else(|_| format!("{template} [template error]"))
}
