//! `write`: create or replace a whole file.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::tool::{
    ActionError,
    Action, ActionKind, Change, FileDiff, Tool, ToolCx, ToolDef, ToolOutput, Touched,
};

use super::guard::check_write;
use super::{Core, line_count, short, str_arg, write_atomically};

pub(crate) struct WriteTool {
    def: ToolDef,
    core: Arc<Core>,
}

impl WriteTool {
    pub fn new(core: Arc<Core>) -> Self {
        WriteTool {
            def: ToolDef {
                name: "write".into(),
                description: "Write a whole file, replacing it if it exists. Example: \
                              {\"path\": \"notes.txt\", \"content\": \"hello\"}."
                    .into(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"]
                }),
                read_only: false,
            },
            core,
        }
    }

    fn validate(&self, input: &Value, cx: &ToolCx) -> Result<PathBuf, ActionError> {
        let path = str_arg(input, "path")?;
        str_arg(input, "content")?;
        let abs = cx.resolve(path);
        check_write(cx, &self.core.home_root, &abs)?;
        Ok(abs)
    }
}

impl Tool for WriteTool {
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
            format!("write {}", short(input["path"].as_str().unwrap_or(""))),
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
            let content = input["content"].as_str().unwrap_or("");
            if abs.is_dir() {
                return ToolOutput::failed(format!("{shown} is a folder"));
            }
            let previous = tokio::fs::read(&abs).await.ok();
            if let Err(e) = write_atomically(&abs, content.as_bytes()) {
                return ToolOutput::failed(format!("cannot write {shown}: {e}"));
            }
            let lines = line_count(content);
            let rel = cx.rel(&abs).unwrap_or_else(|| shown.clone());
            let mut out = ToolOutput::ok(format!("wrote {shown} ({lines} lines)"))
                .with_summary(format!("{shown} ({lines} lines)"));
            out.touched = vec![Touched {
                path: rel.clone(),
                change: if previous.is_some() { Change::Modified } else { Change::Created },
            }];
            out.diffs = vec![FileDiff {
                path: rel,
                old: previous
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default(),
                new: content.to_string(),
            }];
            out
        })
    }
}
