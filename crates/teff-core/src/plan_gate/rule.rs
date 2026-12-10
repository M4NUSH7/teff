use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use ignore::gitignore::GitignoreBuilder;
use regex::Regex;

use super::{Depth, RuleScore};
use crate::config;

pub struct RuleCx<'a> {
    pub weights: &'a config::Difficulty,
    pub steps_at: f32,
    pub importers: &'a dyn Fn(&str) -> usize,
    pub prior_failure: &'a dyn Fn(&str) -> bool,
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some_and(|s| s != "..") => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

pub fn named_paths(prompt: &str, root: &Path) -> Vec<String> {
    let root = lexical(root);
    let mut named = Vec::new();
    for token in prompt.split(|c: char| c.is_whitespace() || "\"'`[](){},".contains(c)) {
        let token = token.trim_end_matches(['.', ',', ':', ';', '!', '?', ')']);
        if token.is_empty()
            || token.contains("://")
            || token.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            continue;
        }
        if let Some(hex) = token.strip_prefix('#')
            && matches!(hex.len(), 3 | 6 | 8)
            && hex.chars().all(|c| c.is_ascii_hexdigit())
        {
            continue;
        }
        let extension = token.rsplit_once('.').is_some_and(|(name, ext)| {
            name.chars().last().is_some_and(char::is_alphabetic)
                && (1..=8).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        });
        if !token.contains(['/', '\\']) && !extension {
            continue;
        }
        let token = token.replace('\\', "/");
        let path = lexical(Path::new(&token));
        let path = if path.is_absolute() {
            path
        } else {
            lexical(&root.join(path))
        };
        let mut parts = path.components();
        let inside = root.components().all(|r| {
            parts.next().is_some_and(|p| {
                if cfg!(windows) {
                    p.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&r.as_os_str().to_string_lossy())
                } else {
                    p == r
                }
            })
        });
        let relative = if inside { parts.as_path() } else { &path }
            .to_string_lossy()
            .replace('\\', "/");
        if relative.is_empty() {
            continue;
        }
        if !named.contains(&relative) {
            named.push(relative);
        }
        if named.len() == 10 {
            break;
        }
    }
    named
}

pub fn rule_score(prompt: &str, named: &[String], cx: &RuleCx<'_>) -> RuleScore {
    static DEP: OnceLock<Regex> = OnceLock::new();
    let dep = DEP.get_or_init(|| Regex::new(r"\b(cargo add|npm (i|install)|pnpm add|yarn add|pip install|uv add|poetry add|go get)\b|\b(add|install|introduce|upgrade|bump)\b.{0,40}\b(dependency|dependencies|crate|package|library)\b").expect("dependency expression"));
    let mut globs = GitignoreBuilder::new("");
    for pattern in &cx.weights.risk_patterns {
        let _ = globs.add_line(None, pattern);
    }
    let matcher = globs.build().ok();
    let files = (named.len() as f32 / 10.0).min(1.0);
    let lines = (prompt.split_whitespace().count() as f32 / 120.0).min(1.0);
    let importers =
        (named.iter().map(|p| (cx.importers)(p)).max().unwrap_or(0) as f32 / 20.0).min(1.0);
    let new_dependency = f32::from(dep.is_match(&prompt.to_lowercase()));
    let risk_path = f32::from(named.iter().any(|p| {
        if p.is_empty() || Path::new(p).has_root() || p.starts_with("..") {
            return false;
        }
        matcher
            .as_ref()
            .is_some_and(|m| m.matched_path_or_any_parents(p, false).is_ignore())
    }));
    let prior_failure = f32::from(named.iter().any(|p| (cx.prior_failure)(p)));
    let w = cx.weights;
    let score = (w.files as f32 * files
        + w.lines as f32 * lines
        + w.importers as f32 * importers
        + w.new_dependency as f32 * new_dependency
        + w.risk_path as f32 * risk_path
        + w.prior_failure as f32 * prior_failure)
        .clamp(0.0, 1.0);
    RuleScore {
        score,
        files,
        lines,
        importers,
        new_dependency,
        risk_path,
        prior_failure,
        named: named.to_vec(),
    }
}

pub fn rule_depth(s: &RuleScore, steps_at: f32) -> Depth {
    if s.score >= steps_at {
        Depth::Steps
    } else {
        Depth::Line
    }
}
