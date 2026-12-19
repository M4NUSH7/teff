//! The `code` tool and the two shapers that put the code index in front of the model: an
//! outline for large first reads and symbol-collapsed search results (plan section 25).

mod batch;
mod collapse;
mod graph;
mod history;
mod ops;
mod outline;
mod pattern;

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::engine::EngineBuilder;
use crate::index::CodeIndex;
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
        let mut description = "Query the code index with one operation: map, find, show, callers, callees or pattern.\n\
                               path: the shortest chain from id to `to`, at most 8 steps.\n\
                               affected: what reaches id, then the tests to run.\n\
                               explain: one card for a symbol.\n\
                               file: one card for a file.\n\
                               query: the best nodes for a topic within budget tokens.\n\
                               hubs: the most connected nodes by in, out or total.\n\
                               history: every change of a file or symbol.\n\
                               diff: the hunks of a file in a commit, or the uncommitted change.\n\
                               Rows start with an id that code and memory open accept; find also takes tag:<name>. \
                               Example: {\"op\": \"find\", \"query\": \"main\"}."
            .to_string();
        let mut schema = json!({
                    "type": "object",
                    "properties": {
                        "op": {"type": "string", "enum": ["map", "find", "show", "callers", "callees", "pattern", "path", "affected", "explain", "file", "query", "hubs", "history", "diff"]},
                        "path": {"type": "string", "description": "map: folder or file to map; file, diff: the file"},
                        "budget": {"type": "integer", "minimum": 100, "maximum": 8000,
                                   "description": "map: token budget, default 1500; query: default 600, at most 2000"},
                        "query": {"type": "string", "description": "find: name, signature text or tag:<name>; query: the topic"},
                        "id": {"type": "string", "description": "show, callers, callees: symbol id; path, affected, explain, history: id, path or name"},
                        "to": {"type": "string", "description": "path: where the chain ends"},
                        "by": {"type": "string", "enum": ["in", "out", "total"], "description": "hubs: edges counted, default total"},
                        "commit": {"type": "string", "description": "diff: the commit; none shows the uncommitted change"},
                        "before": {"type": "string", "description": "history: only changes older than this commit"},
                        "from_line": {"type": "integer", "minimum": 1, "description": "diff: first line of a long diff to show"},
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
    Path,
    Affected,
    Explain,
    File,
    Query,
    Hubs,
    History,
    Diff,
}

impl Op {
    /// The operations that read, or may print, the file named by `path`.
    fn names_a_file(self) -> bool {
        matches!(self, Op::Map | Op::File | Op::History | Op::Diff)
    }
}

struct Args<'a> {
    op: Op,
    path: Option<&'a str>,
    budget: Option<usize>,
    query: Option<&'a str>,
    id: Option<&'a str>,
    limit: Option<usize>,
    pattern: Option<pattern::PatternArgs>,
    to: Option<&'a str>,
    by: Option<&'a str>,
    commit: Option<&'a str>,
    before: Option<&'a str>,
    from_line: Option<usize>,
}

fn args(input: &Value) -> Result<Args<'_>, String> {
    let op = match str_arg(input, "op")? {
        "map" => Op::Map,
        "find" => Op::Find,
        "show" => Op::Show,
        "callers" => Op::Callers,
        "callees" => Op::Callees,
        "pattern" => Op::Pattern,
        "path" => Op::Path,
        "affected" => Op::Affected,
        "explain" => Op::Explain,
        "file" => Op::File,
        "query" => Op::Query,
        "hubs" => Op::Hubs,
        "history" => Op::History,
        "diff" => Op::Diff,
        other => {
            return Err(format!(
                "unknown op `{other}`; use map, find, show, callers, callees, pattern, path, affected, explain, file, query, hubs, history or diff"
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
        to: opt_str(input, "to")?,
        by: opt_str(input, "by")?,
        commit: opt_str(input, "commit")?,
        before: opt_str(input, "before")?,
        from_line: opt_u64(input, "from_line")?.map(|n| n as usize),
    };
    match op {
        Op::Find if a.query.is_none() => Err("find needs `query`".into()),
        Op::Show | Op::Callers | Op::Callees | Op::Affected | Op::Explain if a.id.is_none() => Err("missing `id`".into()),
        Op::Path if a.id.is_none() || a.to.is_none() => Err("path needs `id` and `to`".into()),
        Op::File | Op::Diff if a.path.is_none() => Err("missing `path`".into()),
        Op::Query if a.query.is_none() => Err("query needs `query`".into()),
        Op::History if a.id.is_none() && a.path.is_none() => Err("history needs `id` or `path`".into()),
        Op::Hubs if a.by.is_some_and(|by| !matches!(by, "in" | "out" | "total")) => Err("`by` is in, out or total".into()),
        _ => Ok(a),
    }
}

/// Answers one operation other than `pattern` from the index.
fn answer(index: &CodeIndex, a: &Args<'_>, filters: &[Arc<dyn SearchFilter>]) -> Result<String, String> {
    let id = a.id.unwrap_or("");
    let path = a.path.unwrap_or("");
    match a.op {
        Op::Map => ops::map(index, a.path, a.budget, filters),
        Op::Find => match a.query.unwrap_or("").strip_prefix("tag:") {
            Some(tag) => crate::index::tags::find(index, tag),
            None => ops::find(index, a.query.unwrap_or(""), a.limit, filters),
        },
        Op::Show => ops::show(index, id),
        Op::Callers => ops::callers(index, id),
        Op::Callees => ops::callees(index, id),
        Op::Path => graph::path(index, id, a.to.unwrap_or("")),
        Op::Affected => graph::affected(index, id),
        Op::Explain => graph::explain(index, id),
        Op::File => graph::file(index, path),
        Op::Query => graph::query(index, a.query.unwrap_or(""), a.budget),
        Op::Hubs => graph::hubs(index, a.by.unwrap_or("total")),
        Op::History => history::history(index, a.id.or(a.path).unwrap_or(""), a.before),
        Op::Diff => history::diff(index, path, a.commit, a.from_line),
        Op::Pattern => unreachable!("pattern dispatched before the index"),
    }
}

/// Indexes the files these operations name, by path or by symbol id, before any of them runs.
async fn touch(cx: &ToolCx, inputs: &[Value]) {
    let Some(index) = cx.index.clone() else {
        return;
    };
    let field = |input: &Value, key: &str| input.get(key).and_then(Value::as_str).map(str::to_owned);
    let paths: Vec<String> = inputs
        .iter()
        .filter_map(|i| field(i, "path"))
        .filter_map(|p| cx.rel(&cx.resolve(&p)))
        .collect();
    let ids: Vec<String> = inputs.iter().filter_map(|i| field(i, "id")).collect();
    let _ = tokio::task::spawn_blocking(move || {
        for path in paths {
            index.touch_logged(&path);
        }
        for id in ids {
            index.touch_id(crate::index::strip(&id));
        }
    })
    .await;
}

/// The operations whose answer a partial index can make look empty.
fn whole_index(op: Op) -> bool {
    matches!(op, Op::Map | Op::Find | Op::Callers | Op::Callees | Op::Path | Op::Affected | Op::Explain | Op::File | Op::Query | Op::Hubs)
}

/// The progress line while an index built on first touch is still filling.
fn filling_note(index: &CodeIndex) -> Option<String> {
    let (done, total) = index.filling().ok().flatten()?;
    Some(format!("index is filling: {done} of {total} files"))
}

/// Puts `note` last on the answer, a failure included.
fn add_note(answer: Result<String, String>, note: Option<&str>) -> Result<String, String> {
    let Some(note) = note else {
        return answer;
    };
    answer
        .map(|text| format!("{text}\n{note}"))
        .map_err(|e| format!("{e}\n{note}"))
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
        if let Some(items) = self.items(input)? {
            let mut action = Action::new(ActionKind::Read, format!("code {}", self.target(input)));
            action.paths.push(cx.root.clone());
            let filters = self.filters();
            for a in items.iter().filter_map(|item| args(item).ok()) {
                if let Some(p) = a.path
                    && a.op.names_a_file()
                    && !ops::filtered(&filters, p)
                {
                    let path = cx.resolve(p.strip_prefix("f:").unwrap_or(p));
                    if !action.paths.contains(&path) {
                        action.paths.push(path);
                    }
                }
            }
            return Ok(vec![action]);
        }
        let a = args(input)?;
        let filters = self.filters();
        let root = match a.path {
            Some(p) if a.op.names_a_file() && !ops::filtered(&filters, p) => cx.resolve(p.strip_prefix("f:").unwrap_or(p)),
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
                    touch(cx, &items).await;
                    let filters = self.filters();
                    let done =
                        batch::run(cx.index.clone(), items, &filters, &cx.root, &cx.cancel).await;
                    let whole = |item: &Value| args(item).is_ok_and(|a| whole_index(a.op));
                    let note = match cx.index.clone() {
                        Some(index) if done.iter().any(|item| whole(&item.args)) => {
                            tokio::task::spawn_blocking(move || filling_note(&index))
                                .await
                                .ok()
                                .flatten()
                        }
                        _ => None,
                    };
                    let sections: Vec<String> = done
                        .into_iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let n = i + 1;
                            let note = note.as_deref().filter(|_| whole(&item.args));
                            match add_note(item.answer, note) {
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
            touch(cx, std::slice::from_ref(&input)).await;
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
            let owned = input.clone();
            let ran = tokio::task::spawn_blocking(move || {
                let a = args(&owned)?;
                let answered = answer(&index, &a, &filters);
                let note = if whole_index(a.op) { filling_note(&index) } else { None };
                add_note(answered, note.as_deref())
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
