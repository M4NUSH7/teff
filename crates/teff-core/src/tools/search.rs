//! `search`: regex over the project's files, walked with the index's ignore rules.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use ignore::overrides::OverrideBuilder;
use regex::RegexBuilder;
use serde_json::{Value, json};

use crate::tool::{
    ActionError,
    Action, ActionKind, Compression, Method, Tool, ToolCx, ToolDef, ToolOutput, half_size_ok,
};

use crate::agents::Access;

use super::log::SearchLog;
use super::{Core, opt_bool, opt_str, opt_u64, short, str_arg};

const DEFAULT_MAX: usize = 100;
const MAX_MAX: usize = 500;
const LINE_CHARS: usize = 300;
/// Files larger than this are skipped.
const MAX_FILE: u64 = 10 * 1024 * 1024;
// [SOT:kernel:parallel-walk] Worker threads of the search walk.
const SEARCH_THREADS: usize = 4;

/// One matching line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Project-relative, `/` separators.
    pub path: String,
    pub line: u32,
    pub text: String,
}

type Predicate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub(crate) struct SearchTool {
    def: ToolDef,
    core: Arc<Core>,
    log: Arc<SearchLog>,
}

impl SearchTool {
    pub fn new(core: Arc<Core>, log: Arc<SearchLog>) -> Self {
        SearchTool {
            def: ToolDef {
                name: "search".into(),
                description: "Search file contents with a regex in Rust syntax. Example: \
                              {\"pattern\": \"fn main\", \"max\": 20}."
                    .into(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string"},
                        "path": {"type": "string", "description": "Folder or file to search"},
                        "glob": {"type": "string", "description": "File glob, relative to the project; the walk respects .gitignore"},
                        "literal": {"type": "boolean", "description": "Match the pattern as plain text"},
                        "ignore_case": {"type": "boolean"},
                        "max": {"type": "integer", "minimum": 1, "maximum": 500,
                                "description": "Most hits, default 100, at most 500"}
                    },
                    "required": ["pattern"]
                }),
                read_only: true,
            },
            core,
            log,
        }
    }
}

struct Args<'a> {
    pattern: &'a str,
    path: Option<&'a str>,
    glob: Option<&'a str>,
    literal: bool,
    ignore_case: bool,
    max: usize,
}

fn args(input: &Value) -> Result<Args<'_>, String> {
    let pattern = str_arg(input, "pattern")?;
    if pattern.is_empty() {
        return Err("`pattern` must not be empty".into());
    }
    let max = opt_u64(input, "max")?.map_or(DEFAULT_MAX, |n| n as usize);
    if max == 0 {
        return Err("`max` must be at least 1".into());
    }
    Ok(Args {
        pattern,
        path: opt_str(input, "path")?,
        glob: opt_str(input, "glob")?,
        literal: opt_bool(input, "literal")?,
        ignore_case: opt_bool(input, "ignore_case")?,
        max: max.min(MAX_MAX),
    })
}

impl Tool for SearchTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        short(input.get("pattern").and_then(Value::as_str).unwrap_or(""))
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let a = args(input)?;
        let root = a.path.map_or_else(|| cx.root.clone(), |p| cx.resolve(p));
        let mut action = Action::new(ActionKind::Search, format!("search {}", short(a.pattern)));
        action.paths.push(root);
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let a = match args(&input) {
                Ok(a) => a,
                Err(e) => return ToolOutput::failed(e),
            };

            // A filter may take a prefix off the pattern and narrow the files.
            let filters = self
                .core
                .search_filters
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let mut pattern = a.pattern.to_string();
            let mut predicate: Option<Predicate> = None;
            for f in &filters {
                if let Some((rest, pred)) = f.take(&pattern) {
                    pattern = rest;
                    predicate = Some(pred);
                    break;
                }
            }
            let source = if a.literal { regex::escape(&pattern) } else { pattern };
            let re = match RegexBuilder::new(&source).case_insensitive(a.ignore_case).build() {
                Ok(re) => re,
                Err(e) => return ToolOutput::failed(format!("bad pattern: {e}")),
            };

            let nth = self.log.bump(&input.to_string());
            let root = a.path.map_or_else(|| cx.root.clone(), |p| cx.resolve(p));
            let job = Job {
                project: cx.root.clone(),
                rel_search: cx.rel(&root),
                root,
                glob: a.glob.map(str::to_string),
                predicate,
                access: cx.access.clone(),
                re,
                max: a.max,
                cancel: cx.cancel.clone(),
            };
            let found = tokio::task::spawn_blocking(move || job.run()).await;
            let (hits, more) = match found {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => return ToolOutput::failed(e),
                Err(e) => return ToolOutput::failed(format!("search failed: {e}")),
            };

            let footer = (more > 0).then(|| format!("[{more} more hits not shown]"));
            if hits.is_empty() {
                return ToolOutput::ok("no matches").with_summary("0 hits");
            }
            let mut rendered = hits
                .iter()
                .map(|h| format!("{}:{}: {}", h.path, h.line, h.text))
                .collect::<Vec<_>>()
                .join("\n");
            if let Some(f) = &footer {
                rendered.push('\n');
                rendered.push_str(f);
            }
            let summary = format!("{} hits", hits.len() + more);

            if !cx.harness().search_shape {
                return ToolOutput::ok(rendered).with_summary(summary);
            }

            let shapers = self
                .core
                .search_shapers
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            for s in shapers {
                let Some(mut shaped) = catch_unwind(AssertUnwindSafe(|| s.shape(&hits, nth, cx)))
                    .ok()
                    .flatten()
                else {
                    continue;
                };
                if let Some(f) = &footer {
                    shaped.push('\n');
                    shaped.push_str(f);
                }
                if half_size_ok(rendered.len(), shaped.len()) {
                    let mut out = ToolOutput::ok(shaped.clone()).with_summary(summary);
                    out.compression = Some(Compression {
                        method: Method::Collapsed,
                        bytes_before: rendered.len() as u64,
                        bytes_after: shaped.len() as u64,
                        blob: None,
                    });
                    return out;
                }
            }
            ToolOutput::ok(rendered).with_summary(summary)
        })
    }
}

/// Everything the blocking walk needs, owned.
struct Job {
    project: PathBuf,
    /// The project-relative search root, `None` when it lies outside the project.
    rel_search: Option<String>,
    root: PathBuf,
    glob: Option<String>,
    predicate: Option<Predicate>,
    /// The agent's access: only files its `read` globs allow are searched.
    access: Option<Arc<Access>>,
    re: regex::Regex,
    max: usize,
    cancel: tokio::sync::watch::Receiver<bool>,
}

impl Job {
    /// The first `max` hits in path order, and how many more there were.
    fn run(self) -> Result<(Vec<Hit>, usize), String> {
        let files = self.files()?;
        let n = files.len();
        let threads = SEARCH_THREADS
            .min(std::thread::available_parallelism().map_or(1, std::num::NonZero::get))
            .min(n);
        let slots: Vec<Mutex<Option<_>>> = (0..n).map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let work = || {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                if *self.cancel.borrow() {
                    break;
                }
                let (rel, abs) = &files[i];
                let mut found: Vec<Hit> = Vec::new();
                let mut past = 0;
                'file: {
                    let Ok(meta) = std::fs::metadata(abs) else { break 'file };
                    if meta.len() > MAX_FILE {
                        break 'file;
                    }
                    let Ok(bytes) = std::fs::read(abs) else { break 'file };
                    if bytes[..bytes.len().min(8192)].contains(&0) {
                        break 'file;
                    }
                    let text = String::from_utf8_lossy(&bytes);
                    for (i, line) in text.lines().enumerate() {
                        if !self.re.is_match(line) {
                            continue;
                        }
                        if found.len() < self.max {
                            found.push(Hit {
                                path: rel.clone(),
                                line: (i + 1) as u32,
                                text: cut_line(line),
                            });
                        } else {
                            past += 1;
                        }
                    }
                }
                if let Ok(mut slot) = slots[i].lock() {
                    *slot = Some((found, past));
                }
            }
        };
        if threads <= 1 || n < 32 {
            work();
        } else {
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(work);
                }
            });
        }
        if *self.cancel.borrow() {
            return Err("cancelled".into());
        }
        let mut hits: Vec<Hit> = Vec::new();
        let mut more = 0;
        for slot in slots {
            let (found, past) = slot.into_inner().unwrap_or_default().unwrap_or_default();
            more += past;
            for hit in found {
                if hits.len() < self.max {
                    hits.push(hit);
                } else {
                    more += 1;
                }
            }
        }
        Ok((hits, more))
    }

    /// Files to search as `(project-relative path, absolute path)`, in path order.
    fn files(&self) -> Result<Vec<(String, PathBuf)>, String> {
        if self.root.is_file() {
            let rel = self
                .rel_search
                .clone()
                .unwrap_or_else(|| self.root.to_string_lossy().replace('\\', "/"));
            if rel == ".teff/state" || rel.starts_with(".teff/state/") {
                return Ok(Vec::new());
            }
            return Ok(vec![(rel, self.root.clone())]);
        }
        if !self.root.is_dir() {
            return Err(format!("{} does not exist", self.root.display()));
        }
        // Inside the project the walk starts at the project root, so the ignore files above
        // the search folder still apply; the search folder prunes it.
        let (base, prune) = match &self.rel_search {
            Some(rel) if rel != "." => (self.project.clone(), Some(self.project.join(rel))),
            Some(_) => (self.project.clone(), None),
            None => (self.root.clone(), None),
        };
        let glob = match &self.glob {
            Some(g) => {
                let mut ob = OverrideBuilder::new(&base);
                ob.add(g).map_err(|e| format!("bad glob: {e}"))?;
                Some(ob.build().map_err(|e| format!("bad glob: {e}"))?)
            }
            None => None,
        };
        let mut walker = crate::index::walker(&base);
        walker.filter_entry(move |e| {
            e.file_name() != ".git"
                && prune
                    .as_ref()
                    .is_none_or(|p| e.path().starts_with(p) || p.starts_with(e.path()))
        });
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for entry in walker.build().flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let abs = entry.into_path();
            if let Some(p) = self.rel_search.as_ref().filter(|r| *r != ".") {
                let prune = self.project.join(p);
                if !abs.starts_with(&prune) {
                    continue;
                }
            }
            if glob.as_ref().is_some_and(|g| !g.matched(&abs, false).is_whitelist()) {
                continue;
            }
            let rel = rel_to(&base, &abs);
            if rel == ".teff/state" || rel.starts_with(".teff/state/") {
                continue;
            }
            if self.predicate.as_ref().is_some_and(|p| !p(&rel)) {
                continue;
            }
            if self.access.as_ref().is_some_and(|a| !a.allows_read(&rel)) {
                continue;
            }
            files.push((rel, abs));
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(files)
    }
}

fn rel_to(base: &Path, abs: &Path) -> String {
    abs.strip_prefix(base)
        .unwrap_or(abs)
        .to_string_lossy()
        .replace('\\', "/")
}

fn cut_line(line: &str) -> String {
    if line.chars().count() > LINE_CHARS {
        let mut s: String = line.chars().take(LINE_CHARS).collect();
        s.push('…');
        s
    } else {
        line.to_string()
    }
}
