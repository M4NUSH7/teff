//! The replay benchmark (plan section 25, "Benchmarks"): recorded outputs, files and hits run
//! through the code that compresses them, checking that every string the model needs survives.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use teff_store::Db;

use crate::code_tool::{collapse, shape_file};
use crate::index::CodeIndex;
use crate::tokens;
use crate::tool::half_size_ok;
use crate::tools::Hit;
use crate::tools::cut::cut;

/// The shell cut budget the fixtures use unless they set `max_chars`.
const DEFAULT_MAX_CHARS: usize = 4000;

/// One recorded case: `benchmarks/replay/<name>.json`.
#[derive(Clone, Debug, Deserialize)]
pub struct Fixture {
    pub name: String,
    /// `shell`, `read` or `search`.
    pub kind: String,
    /// Strings that must appear in what the model would see.
    pub expect: Vec<String>,
    /// `shell`: the cut budget in characters (default 4000).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// `shell`: the recorded output.
    #[serde(default)]
    pub output: Option<String>,
    /// `read`, `search`: a folder under `benchmarks/replay/projects/`.
    #[serde(default)]
    pub project: Option<String>,
    /// `read`: the file, relative to the project.
    #[serde(default)]
    pub path: Option<String>,
    /// `search`: the recorded hits.
    #[serde(default)]
    pub hits: Option<Vec<FixtureHit>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FixtureHit {
    pub path: String,
    pub line: u32,
    pub text: String,
}

/// The outcome of one fixture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    /// `truncated` (shell), `outline` (read) or `collapsed` (search).
    pub method: String,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub tokens_before: usize,
    pub tokens_after: usize,
    /// Expected strings missing from the result.
    pub lost: Vec<String>,
    /// False when the rewrite did not apply and the original was checked instead.
    pub applied: bool,
}

/// Runs every `*.json` fixture in `dir`, in name order.
pub fn replay(dir: &Path) -> Result<Vec<Row>, String> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mut projects = Projects::new(dir.join("projects"));
    let mut rows = Vec::with_capacity(files.len());
    for file in files {
        let text = fs::read_to_string(&file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let fixture: Fixture =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        rows.push(run(&fixture, &mut projects).map_err(|e| format!("{}: {e}", fixture.name))?);
    }
    Ok(rows)
}

fn run(f: &Fixture, projects: &mut Projects) -> Result<Row, String> {
    let (method, before, after) = match f.kind.as_str() {
        "shell" => {
            let output = f
                .output
                .as_deref()
                .ok_or("a shell fixture needs `output`")?;
            let cut = cut(output, f.max_chars.unwrap_or(DEFAULT_MAX_CHARS));
            ("truncated", output.to_string(), cut)
        }
        "read" => {
            let project = f
                .project
                .as_deref()
                .ok_or("a read fixture needs `project`")?;
            let path = f.path.as_deref().ok_or("a read fixture needs `path`")?;
            let (index, root) = projects.open(project)?;
            let content = fs::read_to_string(root.join(path))
                .map_err(|e| format!("cannot read {project}/{path}: {e}"))?;
            let outline =
                shape_file(&index, path, &content).filter(|o| half_size_ok(content.len(), o.len()));
            ("outline", content, outline)
        }
        "search" => {
            let project = f
                .project
                .as_deref()
                .ok_or("a search fixture needs `project`")?;
            let recorded = f.hits.as_deref().ok_or("a search fixture needs `hits`")?;
            let (index, _) = projects.open(project)?;
            let hits: Vec<Hit> = recorded
                .iter()
                .map(|h| Hit {
                    path: h.path.clone(),
                    line: h.line,
                    text: h.text.clone(),
                })
                .collect();
            let raw = hits
                .iter()
                .map(|h| format!("{}:{}: {}", h.path, h.line, h.text))
                .collect::<Vec<_>>()
                .join("\n");
            let collapsed = collapse(&hits, &index).filter(|c| half_size_ok(raw.len(), c.len()));
            ("collapsed", raw, collapsed)
        }
        other => return Err(format!("unknown kind `{other}`")),
    };
    let applied = after.is_some();
    let seen = after.as_deref().unwrap_or(&before);
    let lost = f
        .expect
        .iter()
        .filter(|s| !seen.contains(s.as_str()))
        .cloned()
        .collect();
    Ok(Row {
        name: f.name.clone(),
        method: method.to_string(),
        bytes_before: before.len(),
        bytes_after: seen.len(),
        tokens_before: tokens::count(&before),
        tokens_after: tokens::count(seen),
        lost,
        applied,
    })
}

/// One line per fixture, one per operation, then the total. Sizes are bytes and `o200k_base`
/// tokens, counted on both sides of every row.
pub fn report(rows: &[Row]) -> String {
    let mut out = String::new();
    for r in rows {
        out.push_str(&format!(
            "{:<28} {:<9} bytes {:>6} -> {:>6}  tokens {:>5} -> {:>5}  {}",
            r.name,
            r.method,
            r.bytes_before,
            r.bytes_after,
            r.tokens_before,
            r.tokens_after,
            if r.applied { "applied" } else { "kept raw" }
        ));
        if !r.lost.is_empty() {
            out.push_str(&format!("  LOST {:?}", r.lost));
        }
        out.push('\n');
    }
    let mut methods: Vec<&str> = rows.iter().map(|r| r.method.as_str()).collect();
    methods.sort();
    methods.dedup();
    for m in methods {
        let (b, a, tb, ta, n) =
            rows.iter()
                .filter(|r| r.method == m)
                .fold((0, 0, 0, 0, 0), |t, r| {
                    (
                        t.0 + r.bytes_before,
                        t.1 + r.bytes_after,
                        t.2 + r.tokens_before,
                        t.3 + r.tokens_after,
                        t.4 + 1,
                    )
                });
        out.push_str(&format!(
            "{m}: {n} fixtures, bytes {b} -> {a} ({}% saved), tokens {tb} -> {ta} ({}% saved)\n",
            saved(b, a),
            saved(tb, ta)
        ));
    }
    let before: usize = rows.iter().map(|r| r.bytes_before).sum();
    let after: usize = rows.iter().map(|r| r.bytes_after).sum();
    out.push_str(&format!(
        "bytes {before} -> {after} ({}% saved, per operation)",
        saved(before, after)
    ));
    out
}

fn saved(before: usize, after: usize) -> usize {
    (before.saturating_sub(after) * 100).checked_div(before).unwrap_or(0)
}

/// Fixture projects, each copied once to a temporary folder and indexed there.
struct Projects {
    source: PathBuf,
    open: HashMap<String, Indexed>,
}

/// Field order matters: the index (and its database) drops before the folder is removed.
struct Indexed {
    index: Arc<CodeIndex>,
    root: PathBuf,
    _dir: TempDir,
}

impl Projects {
    fn new(source: PathBuf) -> Self {
        Projects {
            source,
            open: HashMap::new(),
        }
    }

    fn open(&mut self, name: &str) -> Result<(Arc<CodeIndex>, PathBuf), String> {
        if !self.open.contains_key(name) {
            let from = self.source.join(name);
            if !from.is_dir() {
                return Err(format!("no fixture project {}", from.display()));
            }
            let dir = TempDir::new()?;
            let root = dir.0.join("project");
            copy_tree(&from, &root)?;
            let db = Arc::new(
                Db::open(&dir.0.join("teff.db"))
                    .map_err(|e| format!("cannot open a store: {e}"))?,
            );
            let index = CodeIndex::open(db, root.clone()).map_err(|e| e.to_string())?;
            index.rebuild().map_err(|e| e.to_string())?;
            self.open.insert(
                name.to_string(),
                Indexed {
                    index: Arc::new(index),
                    root,
                    _dir: dir,
                },
            );
        }
        let p = &self.open[name];
        Ok((p.index.clone(), p.root.clone()))
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|e| format!("cannot read {}: {e}", from.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let target = to.join(path.file_name().unwrap_or_default());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            fs::copy(&path, &target).map_err(|e| format!("cannot copy {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// A temporary folder, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "teff-replay-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(TempDir(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
