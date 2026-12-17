//! `edit`: exact string replacement in an existing file.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::tool::{
    ActionError,
    Action, ActionKind, Change, FileDiff, Tool, ToolCx, ToolDef, ToolOutput, Touched,
};

use super::guard::check_write;
use super::{Core, opt_bool, short, str_arg, write_atomically};

pub(crate) struct EditTool {
    def: ToolDef,
    core: Arc<Core>,
}

impl EditTool {
    pub fn new(core: Arc<Core>) -> Self {
        EditTool {
            def: ToolDef {
                name: "edit".into(),
                description: "Replace exact text in a file; old must occur once unless \
                              replace_all is set. Example: {\"path\": \"src/lib.rs\", \
                              \"old\": \"foo\", \"new\": \"bar\"}."
                    .into(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "old": {"type": "string"},
                        "new": {"type": "string"},
                        "replace_all": {"type": "boolean"}
                    },
                    "required": ["path", "old", "new"]
                }),
                read_only: false,
            },
            core,
        }
    }

    fn validate(&self, input: &Value, cx: &ToolCx) -> Result<PathBuf, ActionError> {
        let path = str_arg(input, "path")?;
        let old = str_arg(input, "old")?;
        let new = str_arg(input, "new")?;
        opt_bool(input, "replace_all")?;
        if old.is_empty() {
            return Err("`old` must not be empty".into());
        }
        if old == new {
            return Err("`old` and `new` are the same".into());
        }
        let abs = cx.resolve(path);
        check_write(cx, &self.core.home_root, &abs)?;
        Ok(abs)
    }
}

impl Tool for EditTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        short(input.get("path").and_then(Value::as_str).unwrap_or(""))
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let abs = self.validate(input, cx)?;
        let mut action = Action::new(
            ActionKind::Write,
            format!("edit {}", short(input["path"].as_str().unwrap_or(""))),
        );
        action.paths.push(abs);
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let abs = match self.validate(&input, cx) {
                Ok(a) => a,
                Err(e) => return ToolOutput::failed(e),
            };
            let shown = input["path"].as_str().unwrap_or("").to_string();
            let replace_all = input["replace_all"].as_bool().unwrap_or(false);
            let bytes = match tokio::fs::read(&abs).await {
                Ok(b) => b,
                Err(e) => return ToolOutput::failed(format!("cannot read {shown}: {e}")),
            };
            let Ok(text) = String::from_utf8(bytes) else {
                return ToolOutput::failed(format!("{shown} is not valid UTF-8"));
            };

            // A file with CRLF line endings matches `\n` in `old` and `new` as CRLF.
            let crlf = text.contains("\r\n");
            let fix = |s: &str| {
                if crlf {
                    s.replace("\r\n", "\n").replace('\n', "\r\n")
                } else {
                    s.to_string()
                }
            };
            let old = fix(input["old"].as_str().unwrap_or(""));
            let new = fix(input["new"].as_str().unwrap_or(""));

            let count = text.matches(old.as_str()).count();
            if count == 0 {
                return ToolOutput::failed(format!("`old` not found in {shown} (0 matches)"));
            }
            if count > 1 && !replace_all {
                return ToolOutput::failed(format!(
                    "`old` occurs {count} times in {shown}; add context to make it unique or set replace_all"
                ));
            }
            let updated = if replace_all {
                text.replace(old.as_str(), &new)
            } else {
                text.replacen(old.as_str(), &new, 1)
            };
            if let Err(e) = write_atomically(&abs, updated.as_bytes()) {
                return ToolOutput::failed(format!("cannot write {shown}: {e}"));
            }

            let (added, removed) = diff_counts(&text, &updated);
            let rel = cx.rel(&abs).unwrap_or_else(|| shown.clone());
            let mut out = ToolOutput::ok(format!("edited {shown} (+{added} -{removed} lines)")).with_summary(shown.clone());
            out.touched = vec![Touched {
                path: rel.clone(),
                change: Change::Modified,
            }];
            out.diffs = vec![FileDiff {
                path: rel,
                old: text,
                new: updated,
            }];
            out
        })
    }
}

/// The lines added and the lines removed between `old` and `new`: the one count of an edit.
fn diff_counts(old: &str, new: &str) -> (usize, usize) {
    let (mut added, mut removed) = (0, 0);
    for change in similar::TextDiff::from_lines(old, new).iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (added, removed)
}
