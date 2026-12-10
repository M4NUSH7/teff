//! Code-quality findings on new or changed code, found by comparing each changed file with its `HEAD` version.

mod text;

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use teff_gate::evidence::QualityFinding;

use crate::index::{CodeIndex, Lang, SourceSymbol, SymbolKind, symbols_in_source};
use crate::security::{ProcessSpawn, Spawn, tool_path};

const GROWTH_LINES: usize = 1000;
const PER_RULE: usize = 10;
const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const FIND_LIMIT: usize = 50;
const NO_INDEX: &str = "quality: the code index is off; name checks skipped";

/// What a scan found and what it could not check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QualityReport {
    pub findings: Vec<QualityFinding>,
    pub notes: Vec<String>,
}

/// `git show HEAD:./<rel>` from `root`; `None` outside a repository, for a new or untracked file, or on any git failure.
pub fn head_source(root: &Path, rel: &str) -> Option<String> {
    let git = tool_path("git")?;
    let args = ["show".to_owned(), format!("HEAD:./{rel}")];
    match ProcessSpawn.run(&git, &args, root, GIT_TIMEOUT) {
        Ok((0, text)) => Some(text),
        _ => None,
    }
}

// [SOT:quality:scan] Changed files are compared with their HEAD version; only findings the HEAD version lacks are reported.
pub fn scan_changed(
    root: &Path,
    changed: &[String],
    index: Option<&CodeIndex>,
    head: &dyn Fn(&str) -> Option<String>,
) -> QualityReport {
    let mut report = QualityReport::default();
    let mut names = Names::Unchecked(index);
    for rel in changed {
        let rel = rel.replace('\\', "/");
        let Some(lang) = Lang::from_path(&rel) else { continue };
        if skipped(&rel) {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(root.join(&rel)) else { continue };
        let before = head(&rel);
        let file = File { rel: &rel, lang, source: &source, head: before.as_deref() };
        let found = file.findings(&mut names, &mut report.notes);
        report.findings.extend(found);
    }
    cap(&mut report);
    report
}

// Files of tests, declarations, locks and minified output carry no advice.
fn skipped(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    rel.split('/').any(|part| part == "tests")
        || name.ends_with(".d.ts")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains(".min.")
        || name.ends_with(".lock")
        || name.contains("-lock.")
}

// The name rule needs the index once per scan; its failure is noted once.
enum Names<'a> {
    Unchecked(Option<&'a CodeIndex>),
    Ready(&'a CodeIndex),
    Off,
}

impl<'a> Names<'a> {
    fn index(&mut self, notes: &mut Vec<String>) -> Option<&'a CodeIndex> {
        if let Names::Unchecked(found) = *self {
            *self = match found.filter(|index| index.ensure().is_ok()) {
                Some(index) => Names::Ready(index),
                None => {
                    notes.push(NO_INDEX.into());
                    Names::Off
                }
            };
        }
        match self {
            Names::Ready(index) => Some(*index),
            _ => None,
        }
    }
}

struct File<'a> {
    rel: &'a str,
    lang: Lang,
    source: &'a str,
    head: Option<&'a str>,
}

impl File<'_> {
    fn finding(&self, rule: &str, line: u32, message: String) -> QualityFinding {
        QualityFinding { rule: rule.into(), path: self.rel.into(), line, message }
    }

    fn findings(&self, names: &mut Names, notes: &mut Vec<String>) -> Vec<QualityFinding> {
        let now = symbols_in_source(self.source, self.rel);
        let old = self.head.map(|h| symbols_in_source(h, self.rel)).unwrap_or_default();
        let mut out = Vec::new();
        out.extend(self.file_growth());
        out.extend(self.generic_name(&now, &old, names, notes));
        out.extend(self.no_why(&now, &old));
        if matches!(self.lang, Lang::TypeScript | Lang::Tsx) {
            out.extend(self.surplus("ts_any", text::any_uses, "new use of any; give it a real type"));
            out.extend(self.surplus("ts_string_id", text::string_id_uses, "id typed as plain string; use a named id type"));
        }
        out
    }

    // [SOT:quality:rules] file_growth: a file past 1,000 lines that grew.
    fn file_growth(&self) -> Option<QualityFinding> {
        let now = self.source.lines().count();
        let was = self.head.map_or(0, |h| h.lines().count());
        (now > GROWTH_LINES && now > was)
            .then(|| self.finding("file_growth", 1, format!("file is {now} lines (was {was}); split it before it grows further")))
    }

    // generic_name: an exported name HEAD did not export that another file already exports.
    fn generic_name(
        &self,
        now: &[SourceSymbol],
        old: &[SourceSymbol],
        names: &mut Names,
        notes: &mut Vec<String>,
    ) -> Vec<QualityFinding> {
        let fresh: Vec<&SourceSymbol> = {
            let mut seen = HashSet::new();
            now.iter()
                .filter(|s| s.exported && !idiom(&s.name, self.lang))
                .filter(|s| !old.iter().any(|o| o.exported && o.name == s.name))
                .filter(|s| seen.insert(s.name.clone()))
                .collect()
        };
        if fresh.is_empty() {
            return Vec::new();
        }
        let Some(index) = names.index(notes) else { return Vec::new() };
        let mut out = Vec::new();
        for sym in fresh {
            let Ok(found) = index.find(&sym.name, FIND_LIMIT) else { continue };
            let mut files: Vec<String> = Vec::new();
            for other in found.iter().filter(|o| o.exported && o.name == sym.name) {
                if other.file != self.rel && !files.contains(&other.file) {
                    files.push(other.file.clone());
                }
            }
            let Some(first) = files.first() else { continue };
            let more = match files.len() - 1 {
                0 => String::new(),
                n => format!(" (and {n} more)"),
            };
            out.push(self.finding("generic_name", sym.start_line, format!("exported name {} already exists in {first}{more}", sym.name)));
        }
        out
    }

    // no_why: a definition new against HEAD with no comment line above it.
    fn no_why(&self, now: &[SourceSymbol], old: &[SourceSymbol]) -> Vec<QualityFinding> {
        let lines: Vec<&str> = self.source.lines().collect();
        now.iter()
            .filter(|s| checked_kind(s.kind))
            .filter(|s| !old.iter().any(|o| o.name == s.name && o.kind == s.kind))
            .filter(|s| !(self.lang == Lang::Rust && is_test_fn(&lines, s.start_line)))
            .filter(|s| !text::has_why(&lines, s.start_line, self.lang))
            .map(|s| self.finding("no_why", s.start_line, format!("new {} {} has no one-line comment saying why it exists", s.kind.as_str(), s.name)))
            .collect()
    }

    // The latest uses beyond the count HEAD already had.
    fn surplus(&self, rule: &str, uses: fn(&str) -> Vec<u32>, message: &str) -> Vec<QualityFinding> {
        let lines = uses(self.source);
        let was = self.head.map_or(0, |h| uses(h).len());
        let fresh = lines.len().saturating_sub(was);
        lines[lines.len() - fresh..].iter().map(|line| self.finding(rule, *line, message.into())).collect()
    }
}

fn checked_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Function
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Trait
            | SymbolKind::Interface
            | SymbolKind::Class
            | SymbolKind::TypeAlias
    )
}

fn idiom(name: &str, lang: Lang) -> bool {
    match lang {
        Lang::Rust => matches!(name, "new" | "default" | "from" | "into" | "fmt" | "eq" | "ne" | "hash" | "drop" | "clone" | "deref" | "main"),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => matches!(name, "default" | "index" | "render"),
        Lang::Python => name.starts_with("__") && name.ends_with("__"),
        Lang::Go => matches!(name, "main" | "init"),
    }
}

// An attribute line above the `fn` names a test (`#[test]`, `#[tokio::test]`).
fn is_test_fn(lines: &[&str], start: u32) -> bool {
    let at = (start as usize).saturating_sub(1).min(lines.len());
    lines[..at]
        .iter()
        .rev()
        .map(|l| l.trim())
        .take_while(|l| l.is_empty() || l.starts_with("#[") || l.starts_with("//"))
        .any(|l| l.starts_with("#[test") || l.contains("::test"))
}

// At most ten findings per rule; the rest become one note per rule.
fn cap(report: &mut QualityReport) {
    let mut kept: Vec<QualityFinding> = Vec::new();
    let mut extra: Vec<(String, usize)> = Vec::new();
    for finding in std::mem::take(&mut report.findings) {
        let shown = kept.iter().filter(|k| k.rule == finding.rule).count();
        if shown < PER_RULE {
            kept.push(finding);
        } else if let Some(entry) = extra.iter_mut().find(|(rule, _)| *rule == finding.rule) {
            entry.1 += 1;
        } else {
            extra.push((finding.rule, 1));
        }
    }
    report.findings = kept;
    report.notes.extend(extra.into_iter().map(|(rule, n)| format!("quality: {n} more {rule} findings")));
}
