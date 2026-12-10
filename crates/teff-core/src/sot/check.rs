//! `[SOT:NAME]` tags: the scanner, the write check (plan 26.4 rows 2, 3, 6) and the
//! built-in `PreTool` hook that applies it to `edit` and `write`.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::SotState;
use super::vocab::{Vocabulary, normalize};
use crate::hooks::{Hook, HookDecision, HookEvent, HookKind, HookReply};
use crate::index::Lang;

/// How many lines of a new file a tag must appear in.
pub const HEAD_LINES: u32 = 20;
/// Violations named in a denial.
const SHOWN: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub path: String,
    pub line: u32,
    pub tag: Option<String>,
    pub reason: String,
}

/// Every `[SOT:NAME]` in `text` with its 1-based line, in order. Case-sensitive: `[sot:x]`
/// is not a tag; `[SOT:lower]` is one, with an invalid name.
pub fn tags_in(text: &str) -> Vec<(u32, String)> {
    const OPEN: &str = "[SOT:";
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut rest = line;
        while let Some(at) = rest.find(OPEN) {
            let after = &rest[at + OPEN.len()..];
            let len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            if len > 0 && after[len..].starts_with(']') {
                out.push((i as u32 + 1, after[..len].to_string()));
                rest = &after[len + 1..];
            } else {
                rest = after;
            }
        }
    }
    out
}

/// The files the new-file rule covers: the index's languages plus documentation.
pub fn needs_tag(rel: &str) -> bool {
    if Lang::from_path(rel).is_some() {
        return true;
    }
    let lower = rel.to_ascii_lowercase();
    [".md", ".markdown", ".rst", ".adoc", ".txt"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// What is wrong with writing `new` to `rel` (`old` is `None` for a new file). An empty
/// vocabulary checks nothing.
pub fn check_write(v: &Vocabulary, rel: &str, old: Option<&str>, new: &str) -> Vec<Violation> {
    if v.is_empty() {
        return Vec::new();
    }
    let rel = normalize(rel);
    let tags = tags_in(new);
    let mut out: Vec<Violation> = tags
        .iter()
        .filter_map(|(line, tag)| {
            let reason = match v.get(tag) {
                None => "unknown keyword",
                Some(k) if !k.active => "inactive keyword",
                Some(_) => return None,
            };
            Some(Violation {
                path: rel.clone(),
                line: *line,
                tag: Some(tag.clone()),
                reason: reason.into(),
            })
        })
        .collect();
    // Only a file that can carry a tag is held to it: some keyword must be active.
    if old.is_none()
        && v.settings().new_file_tag
        && v.active().next().is_some()
        && needs_tag(&rel)
        && !tags.iter().any(|(line, _)| *line <= HEAD_LINES)
    {
        out.push(Violation {
            path: rel,
            line: 1,
            tag: None,
            reason: "new file needs a [SOT:...] tag".into(),
        });
    }
    out
}

/// `sot: {path}:{line} {reason}` for the first three, `; ` between them.
pub fn deny_reason(violations: &[Violation]) -> String {
    let mut parts: Vec<String> = violations
        .iter()
        .take(SHOWN)
        .map(|v| {
            let tag = v.tag.as_ref().map(|t| format!(" [SOT:{t}]")).unwrap_or_default();
            format!("sot: {}:{} {}{tag}", v.path, v.line, v.reason)
        })
        .collect();
    if violations.len() > SHOWN {
        parts.push(format!("and {} more", violations.len() - SHOWN));
    }
    parts.join("; ")
}

/// The `PreTool` hook for `edit` and `write`.
pub struct CheckHook {
    state: Arc<SotState>,
}

impl CheckHook {
    pub fn new(state: Arc<SotState>) -> Self {
        CheckHook { state }
    }

    /// The violations of the call's result; `None` when the call is left to the tool (bad
    /// arguments, a path outside the project, a replacement that does not apply).
    async fn violations(&self, tool: &str, input: &Value) -> Option<Vec<Violation>> {
        let path = input.get("path")?.as_str()?;
        let root = self.state.root();
        let abs = if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            root.join(path)
        };
        let rel = relative(root, &abs)?;
        let existing = match tokio::fs::read(&abs).await {
            Ok(bytes) => Some(String::from_utf8(bytes).ok()?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        let new = match tool {
            "write" => input.get("content")?.as_str()?.to_string(),
            "edit" => apply_edit(
                existing.as_deref()?,
                input.get("old")?.as_str()?,
                input.get("new")?.as_str()?,
                input.get("replace_all").and_then(Value::as_bool).unwrap_or(false),
            )?,
            _ => return None,
        };
        let v = self.state.snapshot();
        Some(check_write(&v, &rel, existing.as_deref(), &new))
    }
}

impl Hook for CheckHook {
    fn name(&self) -> &str {
        "sot-check"
    }

    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        kind == HookKind::PreTool && matches!(tool, Some("edit" | "write"))
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            let HookEvent::PreTool { tool, input, .. } = ev else {
                return HookReply::default();
            };
            match self.violations(tool, input).await {
                Some(v) if !v.is_empty() => HookReply {
                    decision: Some(HookDecision::Deny),
                    reason: Some(deny_reason(&v)),
                    ..HookReply::default()
                },
                _ => HookReply::default(),
            }
        })
    }
}

/// The file after `edit`'s replacement, done the way the tool does it (CRLF files match `\n`
/// as CRLF; `old` must occur once unless `replace_all`). `None` when the tool would fail.
pub fn apply_edit(text: &str, old: &str, new: &str, replace_all: bool) -> Option<String> {
    let crlf = text.contains("\r\n");
    let fix = |s: &str| {
        if crlf {
            s.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            s.to_string()
        }
    };
    let (old, new) = (fix(old), fix(new));
    if old.is_empty() {
        return None;
    }
    let count = text.matches(old.as_str()).count();
    match (count, replace_all) {
        (0, _) => None,
        (1, _) => Some(text.replacen(old.as_str(), &new, 1)),
        (_, true) => Some(text.replace(old.as_str(), &new)),
        (_, false) => None,
    }
}

/// `abs` relative to `root` with `/`, `..` folded; `None` outside it.
pub(crate) fn relative(root: &Path, abs: &Path) -> Option<String> {
    let fold = |p: &Path| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in p.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => {
                    let s = other.as_os_str().to_string_lossy().into_owned();
                    out.push(if cfg!(windows) { s.to_lowercase() } else { s });
                }
            }
        }
        out
    };
    let (r, a) = (fold(root), fold(abs));
    if a.len() <= r.len() || a[..r.len()] != r[..] {
        return None;
    }
    // Keep the original spelling of the part below the root.
    let original: Vec<String> = abs
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let tail = if original.len() == a.len() {
        original[r.len()..].to_vec()
    } else {
        a[r.len()..].to_vec()
    };
    Some(tail.join("/"))
}
