//! The `code` tool and the two shapers that put the code index in front of the model: an
//! outline for large first reads and symbol-collapsed search results (plan section 25).

mod batch;
mod collapse;
mod ops;
mod outline;
mod pattern;

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::engine::EngineBuilder;
use crate::session::Prepared;
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};
use crate::tools::{BuiltinTools, SearchFilter, opt_str, opt_u64, short, str_arg};

pub use collapse::{Collapse, collapse};
pub use outline::{Outline, outline, shape_file};

/// Gives `code` to every agent. `find` and `map` take their `sot:` prefixes from the filters
/// registered on [`BuiltinTools`], the same list `search` uses.
pub struct CodeTools {
    tool: Arc<CodeTool>,
}

impl CodeTools {
    /// `builtin` is where the filters live; `None` means no filters.
    pub fn new(builtin: Option<Arc<BuiltinTools>>) -> Self {
        Self::with_nav_tools(builtin, false)
    }

    /// [`CodeTools::new`] with `index.nav_tools`: `true` adds `ops` to the schema.
    pub fn with_nav_tools(builtin: Option<Arc<BuiltinTools>>, nav_tools: bool) -> Self {
        CodeTools {
            tool: Arc::new(CodeTool::new(builtin, nav_tools)),
        }
    }
}

impl ToolProvider for CodeTools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        vec![self.tool.clone()]
    }
}

/// The wiring line: the `code` tool, the outline read shaper and the collapse search shaper.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    if !p.settings.config.index.enabled {
        return;
    }
    let builtin = b.get::<BuiltinTools>();
    let tools = Arc::new(CodeTools::with_nav_tools(builtin.clone(), p.settings.config.index.nav_tools));
    b.put(tools.clone());
    b.tools(tools);
    if let Some(builtin) = builtin {
        builtin.read_shaper(Arc::new(Outline));
        builtin.search_shaper(Arc::new(Collapse));
    }
}

struct CodeTool {
    def: ToolDef,
    builtin: Option<Arc<BuiltinTools>>,
    nav_tools: bool,
}

impl CodeTool {
    fn new(builtin: Option<Arc<BuiltinTools>>, nav_tools: bool) -> Self {
        let mut description = "Query the code index. `map` ranks the project's symbols to a \
                              token budget (optionally under `path`); `find` looks symbols up \
                              by name or signature; `show` prints one symbol's source by id; \
                              `callers` and `callees` list its call graph (a lower bound). \
                              `pattern` finds code by shape; metavariables `$X` one node, \
                              `$$$X` a list, `$_` any."
            .to_string();
        let mut schema = json!({
                    "type": "object",
                    "properties": {
                        "op": {"type": "string", "enum": ["map", "find", "show", "callers", "callees", "pattern"]},
                        "path": {"type": "string", "description": "map: folder or file to map"},
                        "budget": {"type": "integer", "minimum": 100, "maximum": 8000,
                                   "description": "map: token budget, default 1500"},
                        "query": {"type": "string", "description": "find: name or signature text"},
                        "id": {"type": "string", "description": "show, callers, callees: symbol id"},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 100,
                                  "description": "find: most symbols, default 20"},
                        "pattern": {"type": "string", "description": "pattern: code with $X, $$$X and $_; exclusive with rule"},
                        "rule": {"type": "string", "description": "pattern: one TOML rule; exclusive with pattern"},
                        "lang": {"type": "string", "enum": ["rust", "typescript", "tsx", "javascript", "python", "go"],
                                 "description": "pattern: target language; default from file extension or rule languages"},
                        "fix": {"type": "string", "description": "pattern: replacement template, preview only"}
                    },
                    "required": ["op"]
                });
        if nav_tools {
            schema["properties"]["ops"] = json!({"type": "array", "minItems": 1, "maxItems": 8, "items": {"type": "object"}, "description": "several operations run at the same time, each with the fields above; give op or ops, not both"});
            if let Some(o) = schema.as_object_mut() {
                o.remove("required");
            }
            description.push_str(" `ops` runs up to 8 operations at once and answers them in order; give op or ops, not both.");
        }
        CodeTool {
            def: ToolDef {
                name: "code".into(),
                description,
                schema,
                read_only: true,
            },
            builtin,
            nav_tools,
        }
    }

    fn filters(&self) -> Vec<Arc<dyn SearchFilter>> {
        self.builtin
            .as_ref()
            .map(|b| b.search_filters())
            .unwrap_or_default()
    }

    fn items(&self, input: &Value) -> Result<Option<Vec<Value>>, String> {
        let Some(ops) = input.get("ops") else {
            return Ok(None);
        };
        if !self.nav_tools {
            return Err("unknown field `ops`; call code with one `op`".into());
        }
        if input.get("op").is_some() {
            return Err("give op or ops, not both".into());
        }
        let Value::Array(array) = ops else {
            return Err("`ops` must be an array".into());
        };
        if array.is_empty() || array.len() > batch::MAX_OPS {
            return Err(format!(
                "ops takes 1 to {} items, got {}",
                batch::MAX_OPS,
                array.len()
            ));
        }
        Ok(Some(array.clone()))
    }
}

#[derive(Clone, Copy)]
enum Op {
    Map,
    Find,
    Show,
    Callers,
    Callees,
    Pattern,
}

struct Args<'a> {
    op: Op,
    path: Option<&'a str>,
    budget: Option<usize>,
    query: Option<&'a str>,
    id: Option<&'a str>,
    limit: Option<usize>,
    pattern: Option<pattern::PatternArgs>,
}

fn args(input: &Value) -> Result<Args<'_>, String> {
    let op = match str_arg(input, "op")? {
        "map" => Op::Map,
        "find" => Op::Find,
        "show" => Op::Show,
        "callers" => Op::Callers,
        "callees" => Op::Callees,
        "pattern" => Op::Pattern,
        other => {
            return Err(format!(
                "unknown op `{other}`; use map, find, show, callers, callees or pattern"
            ));
        }
    };
    let a = Args {
        op,
        path: opt_str(input, "path")?,
        budget: opt_u64(input, "budget")?.map(|n| n as usize),
        query: opt_str(input, "query")?,
        id: opt_str(input, "id")?,
        limit: opt_u64(input, "limit")?.map(|n| n as usize),
        pattern: if matches!(op, Op::Pattern) {
            Some(pattern::PatternArgs {
                pattern: opt_str(input, "pattern")?.map(str::to_owned),
                rule: opt_str(input, "rule")?.map(str::to_owned),
                lang: opt_str(input, "lang")?
                    .map(|s| {
                        crate::index::Lang::from_str(s)
                            .ok_or_else(|| format!("unknown language {s}"))
                    })
                    .transpose()?,
                path: opt_str(input, "path")?.map(str::to_owned),
                limit: opt_u64(input, "limit")?
                    .unwrap_or(ops::DEFAULT_LIMIT as u64)
                    .clamp(1, ops::MAX_LIMIT as u64) as usize,
                budget: opt_u64(input, "budget")?
                    .unwrap_or(ops::DEFAULT_BUDGET as u64)
                    .clamp(ops::MIN_BUDGET as u64, ops::MAX_BUDGET as u64)
                    as usize,
                fix: opt_str(input, "fix")?.map(str::to_owned),
            })
        } else {
            None
        },
    };
    match op {
        Op::Find if a.query.is_none() => Err("find needs `query`".into()),
        Op::Show | Op::Callers | Op::Callees if a.id.is_none() => Err("missing `id`".into()),
        _ => Ok(a),
    }
}

impl Tool for CodeTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        if self.nav_tools && let Some(Value::Array(a)) = input.get("ops") {
            return format!("batch {} ops", a.len());
        }
        let op = input.get("op").and_then(Value::as_str).unwrap_or("");
        let what = ["path", "query", "id"]
            .iter()
            .find_map(|k| input.get(*k).and_then(Value::as_str))
            .unwrap_or("");
        short(format!("{op} {what}").trim())
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        if self.items(input)?.is_some() {
            let mut action = Action::new(ActionKind::Read, format!("code {}", self.target(input)));
            action.paths.push(cx.root.clone());
            return Ok(vec![action]);
        }
        let a = args(input)?;
        let filters = self.filters();
        let root = match (a.op, a.path) {
            (Op::Map, Some(p)) if !ops::filtered(&filters, p) => cx.resolve(p),
            _ => cx.root.clone(),
        };
        let mut action = Action::new(ActionKind::Read, format!("code {}", self.target(input)));
        action.paths.push(root);
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            match self.items(&input) {
                Err(e) => return ToolOutput::failed(e),
                Ok(None) => {}
                Ok(Some(items)) => {
                    let Some(index) = cx.index.clone() else {
                        return ToolOutput::failed("code index unavailable");
                    };
                    let filters = self.filters();
                    let done = batch::run(&index, items, &filters, &cx.root, &cx.cancel).await;
                    let sections: Vec<String> = done
                        .iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let n = i + 1;
                            match &item.answer {
                                Ok(text) => format!("[{n}] {}\n{text}", self.target(&item.args)),
                                Err(e) => format!("[{n}] failed: {e}"),
                            }
                        })
                        .collect();
                    return ToolOutput::ok(sections.join("\n\n"))
                        .with_summary(short(&self.target(&input)));
                }
            }
            let a = match args(&input) {
                Ok(a) => a,
                Err(e) => return ToolOutput::failed(e),
            };
            if let Some(args) = a.pattern {
                let root = cx.root.clone();
                let index = cx.index.clone();
                let cancel = cx.cancel.clone();
                let ran = tokio::task::spawn_blocking(move || {
                    pattern::run_with_cancel(&args, &root, index.as_deref(), || *cancel.borrow())
                })
                .await;
                return match ran {
                    Ok(Ok(output)) => {
                        let mut out =
                            ToolOutput::ok(output.text).with_summary(short(&self.target(&input)));
                        if cx.harness().cut && crate::tool::half_size_ok(output.raw_bytes, out.content.len()) {
                            out.compression = Some(crate::tool::Compression {
                                method: crate::tool::Method::Collapsed,
                                bytes_before: output.raw_bytes as u64,
                                bytes_after: out.content.len() as u64,
                                blob: None,
                            });
                        }
                        out
                    }
                    Ok(Err(e)) => ToolOutput::failed(e),
                    Err(e) => ToolOutput::failed(format!("code failed: {e}")),
                };
            }
            let Some(index) = cx.index.clone() else {
                return ToolOutput::failed("code index unavailable");
            };
            let filters = self.filters();
            let op = a.op;
            let (path, query, id) = (
                a.path.map(str::to_string),
                a.query.map(str::to_string),
                a.id.map(str::to_string),
            );
            let (budget, limit) = (a.budget, a.limit);
            let ran = tokio::task::spawn_blocking(move || match op {
                Op::Map => ops::map(&index, path.as_deref(), budget, &filters),
                Op::Find => ops::find(&index, query.as_deref().unwrap_or(""), limit, &filters),
                Op::Show => ops::show(&index, id.as_deref().unwrap_or("")),
                Op::Callers => ops::callers(&index, id.as_deref().unwrap_or("")),
                Op::Callees => ops::callees(&index, id.as_deref().unwrap_or("")),
                Op::Pattern => unreachable!("pattern dispatched before the index guard"),
            })
            .await;
            match ran {
                Ok(Ok(text)) => {
                    let summary = short(&self.target(&input));
                    ToolOutput::ok(text).with_summary(summary)
                }
                Ok(Err(e)) => ToolOutput::failed(e),
                Err(e) => ToolOutput::failed(format!("code failed: {e}")),
            }
        })
    }
}
