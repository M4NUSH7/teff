//! Workflow files: `<project>/.teff/workflows/<name>.toml`, `<home>/workflows/<name>.toml` and the shipped presets,
//! one `extends` chain merged base first. Every problem names file, line, key, the value found and what is accepted.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

use super::rules;
use super::schema::presets::{self, Preset};
use super::schema::{ConfigFile, Registry, path_matches};
use super::workflow::{collect_spans, span_at, typed_key};

/// The longest `extends` chain, leaf included.
const MAX_DEPTH: usize = 8;
/// The most neighbour keys an unknown-key problem lists.
const MAX_NEIGHBOURS: usize = 12;
/// What a workflow name looks like, for messages.
const NAME_RULE: &str = "a name of lower case letters, digits and -, starting with a letter, at most 32 characters";

/// Where a workflow file came from; a project file needs approval for its trusted keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOrigin {
    Shipped,
    Global,
    Project,
}

/// One parsed workflow file: tables of registry keys written without the `workflow.` prefix, a `[config]` table
/// of `config.toml` keys, and its `[[hooks]]` entries under `config.hooks`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowFile {
    pub name: String,
    pub origin: FileOrigin,
    pub path: PathBuf,
    pub extends: Option<String>,
    pub workflow: toml::Table,
    pub config: toml::Table,
}

/// One thing wrong in a workflow file; `Display` is `{file}:{line}: {key}: found {found}; accepted {accepted}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProblem {
    pub file: PathBuf,
    pub line: usize,
    pub key: String,
    pub found: String,
    pub accepted: String,
}

impl fmt::Display for FileProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}: found {}; accepted {}", self.file.display(), self.line, self.key, self.found, self.accepted)
    }
}

// [SOT:workflow:file] Reads one workflow file and checks every key against the registry.
pub fn parse(name: &str, origin: FileOrigin, path: &Path, text: &str) -> Result<WorkflowFile, Vec<FileProblem>> {
    let doc = toml_edit::Document::parse(text).map_err(|e| vec![syntax(path, text, e.span(), e.message())])?;
    let mut root: toml::Table = toml::from_str(text).map_err(|e| vec![syntax(path, text, e.span(), e.message())])?;
    let mut spans = collect_spans(&doc, text);
    array_spans(doc.as_table(), text, "", &mut spans);
    let mut cx = Cx { path, origin, spans, registry: Registry::shared(), problems: Vec::new() };

    let extends = match root.remove("extends") {
        None => None,
        Some(toml::Value::String(base)) if fits(&base) => Some(base),
        Some(other) => {
            cx.add("extends", "extends", other.to_string(), format!("a workflow name: {NAME_RULE}"));
            None
        }
    };
    if let Some(preset) = root.remove("preset") {
        cx.add("preset", "preset", preset.to_string(), "a workflow file names its base with extends".into());
    }
    let mut config = match root.remove("config") {
        None => toml::Table::new(),
        Some(toml::Value::Table(t)) => t,
        Some(other) => {
            cx.add("config", "config", other.to_string(), "a table of config.toml keys".into());
            toml::Table::new()
        }
    };
    let hooks = root.remove("hooks");
    for (k, v) in &config {
        cx.walk(ConfigFile::Config, k, &format!("config.{k}"), v);
    }
    if let Some(hooks) = hooks {
        if config.contains_key("hooks") {
            cx.add("hooks", "hooks", hooks.to_string(), "[[hooks]] or hooks under [config], not both".into());
        } else {
            cx.walk(ConfigFile::Config, "hooks", "hooks", &hooks);
            config.insert("hooks".into(), hooks);
        }
    }
    for (k, v) in &root {
        cx.walk(ConfigFile::Workflow, &format!("workflow.{k}"), k, v);
    }
    if !cx.problems.is_empty() {
        return Err(cx.problems);
    }
    Ok(WorkflowFile { name: name.to_string(), origin, path: path.to_path_buf(), extends, workflow: root, config })
}

/// The files `name` resolves to, base first: the project folder, then `home_root/workflows`, then the shipped preset.
pub fn chain(name: &str, home_root: &Path, project_root: &Path) -> Result<Vec<WorkflowFile>, Vec<FileProblem>> {
    let mut files: Vec<WorkflowFile> = Vec::new();
    let mut next = name.to_string();
    loop {
        if files.iter().any(|f| f.name == next) {
            let mut route: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
            route.push(&next);
            return Err(vec![at_extends(&files, format!("extends loop: {}", route.join(" -> ")))]);
        }
        if files.len() >= MAX_DEPTH {
            return Err(vec![at_extends(&files, "extends deeper than 8".into())]);
        }
        let file = match load_named(&next, home_root, project_root) {
            Ok(file) => file,
            Err(mut problems) => {
                if let (Some(child), Some(first)) = (files.last(), problems.first_mut())
                    && first.key == "(name)"
                {
                    first.file = child.path.clone();
                    first.line = extends_line(&child.path);
                    first.key = "extends".into();
                }
                return Err(problems);
            }
        };
        let base = file.extends.clone();
        files.push(file);
        match base {
            Some(base) => next = base,
            None => break,
        }
    }
    files.reverse();
    Ok(files)
}

/// The chain merged base first: a child's scalar or array replaces the base's; the preset is named for the leaf.
pub fn merged(chain: &[WorkflowFile]) -> Preset {
    let (mut workflow, mut config) = (toml::Table::new(), toml::Table::new());
    for file in chain {
        merge_table(&mut workflow, &file.workflow);
        merge_table(&mut config, &file.config);
    }
    Preset { name: chain.last().map(|f| f.name.clone()).unwrap_or_default(), workflow, config }
}

/// The problems of the file at `path` and of the files it extends.
pub fn check(path: &Path, home_root: &Path, project_root: &Path) -> Vec<FileProblem> {
    let mut problems = Vec::new();
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    if !fits(name) || path.extension().and_then(|e| e.to_str()) != Some("toml") {
        problems.push(FileProblem {
            file: path.to_path_buf(),
            line: 1,
            key: "(name)".into(),
            found: format!("\"{}\"", path.file_name().and_then(|n| n.to_str()).unwrap_or_default()),
            accepted: format!("a file `<name>.toml` where name is {NAME_RULE}"),
        });
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            problems.push(read_problem(path, &e));
            return problems;
        }
    };
    let origin = if path.starts_with(project_root) {
        FileOrigin::Project
    } else if path.starts_with(home_root) {
        FileOrigin::Global
    } else {
        FileOrigin::Project
    };
    match parse(name, origin, path, &text) {
        Err(found) => problems.extend(found),
        Ok(file) => {
            if let Some(base) = &file.extends
                && let Err(found) = chain(base, home_root, project_root)
            {
                problems.extend(found.into_iter().map(|mut p| {
                    if p.key == "(name)" {
                        p.file = path.to_path_buf();
                        p.line = extends_line(path);
                        p.key = "extends".into();
                    }
                    p
                }));
            }
        }
    }
    problems
}

/// Shipped names, then global files, then project files, without repeats.
pub fn names(home_root: &Path, project_root: &Path) -> Vec<String> {
    let mut out: Vec<String> = presets::names().iter().map(ToString::to_string).collect();
    for dir in [home_root.join("workflows"), project_root.join(".teff").join("workflows")] {
        for name in listed(&dir) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Whether `name` is a workflow name: `[a-z][a-z0-9-]{0,31}`.
fn fits(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The names of the `<name>.toml` files in `dir` that fit the name rule, sorted.
fn listed(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let stem = path.file_stem()?.to_str()?;
            (path.extension()?.to_str()? == "toml" && fits(stem)).then(|| stem.to_string())
        })
        .collect();
    found.sort();
    found
}

/// One file by name: the project folder, then the global folder, then the shipped preset.
fn load_named(name: &str, home_root: &Path, project_root: &Path) -> Result<WorkflowFile, Vec<FileProblem>> {
    if fits(name) {
        let dirs = [
            (FileOrigin::Project, project_root.join(".teff").join("workflows")),
            (FileOrigin::Global, home_root.join("workflows")),
        ];
        for (origin, dir) in dirs {
            let path = dir.join(format!("{name}.toml"));
            match std::fs::read_to_string(&path) {
                Ok(text) => return parse(name, origin, &path, &text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(vec![read_problem(&path, &e)]),
            }
        }
        if let Ok(shipped) = presets::load(name) {
            return Ok(WorkflowFile {
                name: shipped.name,
                origin: FileOrigin::Shipped,
                path: PathBuf::from(format!("presets/{name}.toml")),
                extends: None,
                workflow: shipped.workflow,
                config: shipped.config,
            });
        }
    }
    Err(vec![FileProblem {
        file: PathBuf::from(format!("{name}.toml")),
        line: 0,
        key: "(name)".into(),
        found: format!("\"{name}\""),
        accepted: format!("no workflow `{name}`; known: {}", names(home_root, project_root).join(", ")),
    }])
}

fn read_problem(path: &Path, e: &std::io::Error) -> FileProblem {
    FileProblem { file: path.to_path_buf(), line: 1, key: "(read)".into(), found: e.to_string(), accepted: "a readable file".into() }
}

/// A problem on the `extends` line of the last file read.
fn at_extends(files: &[WorkflowFile], accepted: String) -> FileProblem {
    let Some(file) = files.last() else {
        return FileProblem { file: PathBuf::new(), line: 0, key: "extends".into(), found: String::new(), accepted };
    };
    FileProblem {
        file: file.path.clone(),
        line: extends_line(&file.path),
        key: "extends".into(),
        found: file.extends.as_deref().map(|b| format!("\"{b}\"")).unwrap_or_default(),
        accepted,
    }
}

/// The line of the `extends` key in the file at `path`, 1 when it cannot be found.
fn extends_line(path: &Path) -> usize {
    let Ok(text) = std::fs::read_to_string(path) else { return 1 };
    text.lines().position(|l| l.trim_start().starts_with("extends")).map_or(1, |i| i + 1)
}

/// A TOML syntax error: one problem at the parser's line.
fn syntax(path: &Path, text: &str, span: Option<Range<usize>>, message: &str) -> FileProblem {
    let line = span_at(text, span.as_ref().map_or(0, |r| r.start)).line as usize;
    let first = |s: &str| s.lines().next().unwrap_or_default().trim().to_string();
    let mut found = span.and_then(|r| text.get(r)).map(first).unwrap_or_default();
    if found.is_empty() {
        found = text.lines().nth(line.saturating_sub(1)).map(first).unwrap_or_default();
    }
    if found.is_empty() {
        found = format!("end of file ({message})");
    }
    FileProblem { file: path.to_path_buf(), line, key: "(syntax)".into(), found, accepted: "valid TOML".into() }
}

/// The position of every key inside an array of tables, keyed `path.<index>.<key>` (`collect_spans` skips them).
fn array_spans(table: &dyn toml_edit::TableLike, text: &str, prefix: &str, out: &mut BTreeMap<String, super::layers::Span>) {
    for (k, item) in table.iter() {
        let path = if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") };
        match item {
            toml_edit::Item::Table(t) => array_spans(t, text, &path, out),
            toml_edit::Item::ArrayOfTables(items) => {
                for (i, t) in items.iter().enumerate() {
                    let base = format!("{path}.{i}");
                    if let Some(range) = t.span() {
                        out.insert(base.clone(), span_at(text, range.start));
                    }
                    for (k2, _) in t.iter() {
                        if let Some(range) = t.get_key_value(k2).and_then(|(key, _)| key.span()) {
                            out.insert(format!("{base}.{k2}"), span_at(text, range.start));
                        }
                    }
                    array_spans(t, text, &base, out);
                }
            }
            _ => {}
        }
    }
}

/// Tables merge key by key; any other value in `over` replaces the one in `base`.
fn merge_table(base: &mut toml::Table, over: &toml::Table) {
    for (k, v) in over {
        match (base.get_mut(k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge_table(b, o),
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Collects the problems of one file while its tables are walked.
struct Cx<'a> {
    path: &'a Path,
    origin: FileOrigin,
    spans: BTreeMap<String, super::layers::Span>,
    registry: &'static Registry,
    problems: Vec<FileProblem>,
}

impl Cx<'_> {
    /// The line of the span path, or of its nearest ancestor, or 1.
    fn line_of(&self, span: &str) -> usize {
        let mut at = span;
        loop {
            if let Some(found) = self.spans.get(at) {
                return found.line as usize;
            }
            match at.rfind('.') {
                Some(i) => at = &at[..i],
                None => return 1,
            }
        }
    }

    fn add(&mut self, span: &str, key: &str, found: String, accepted: String) {
        let line = self.line_of(span);
        self.problems.push(FileProblem { file: self.path.to_path_buf(), line, key: key.to_string(), found, accepted });
    }

    /// Checks `value` at registry path `reg`; tables and arrays of tables are walked key by key.
    fn walk(&mut self, file: ConfigFile, reg: &str, span: &str, value: &toml::Value) {
        let known = self.registry.get(reg).is_some();
        match value {
            toml::Value::Table(t) if !known => {
                for (k, v) in t {
                    self.walk(file, &format!("{reg}.{k}"), &format!("{span}.{k}"), v);
                }
            }
            toml::Value::Array(items) if !known && !items.is_empty() && items.iter().all(toml::Value::is_table) => {
                for (i, item) in items.iter().enumerate() {
                    if let toml::Value::Table(t) = item {
                        for (k, v) in t {
                            self.walk(file, &format!("{reg}.{k}"), &format!("{span}.{i}.{k}"), v);
                        }
                    }
                }
            }
            _ => self.leaf(file, reg, span, value),
        }
    }

    fn leaf(&mut self, file: ConfigFile, reg: &str, span: &str, value: &toml::Value) {
        // A shipped preset's agent entries are read by `agent_entries`, not by the registry.
        if self.origin == FileOrigin::Shipped && presets::is_agent_entry(reg) {
            return;
        }
        // `agents.<role>.models` and `.mcp` are spellings of the role lists, checked under those rows.
        let typed = reg.strip_prefix("workflow.").and_then(typed_key).map(|rel| format!("workflow.{rel}"));
        let checked = typed.as_deref().unwrap_or(reg);
        let found = value.to_string();
        let Some(key) = self.registry.get(checked) else {
            let accepted = self.elsewhere(file, reg).unwrap_or_else(|| neighbours(self.registry, file, reg));
            self.add(span, reg, found, accepted);
            return;
        };
        if key.file != file {
            let accepted = format!("a key of {}", key.file.name());
            self.add(span, reg, found, accepted);
            return;
        }
        match serde_json::to_value(value) {
            Ok(json) => {
                if let Err(message) = rules::check(checked, &json) {
                    self.add(span, reg, found, message);
                }
            }
            Err(e) => self.add(span, reg, found, e.to_string()),
        }
    }

    /// The hint for a key that exists in the other file.
    fn elsewhere(&self, file: ConfigFile, reg: &str) -> Option<String> {
        match file {
            ConfigFile::Workflow => {
                let rel = reg.strip_prefix("workflow.")?;
                let key = self.registry.get(rel)?;
                (key.file == ConfigFile::Config).then(|| format!("{rel} belongs in config.toml: write it under [config]"))
            }
            ConfigFile::Config => {
                let key = self.registry.get(&format!("workflow.{reg}"))?;
                (key.file == ConfigFile::Workflow)
                    .then(|| format!("workflow.{reg} belongs in workflow.toml: write it as a top-level table"))
            }
        }
    }
}

/// `known keys here: ...`: up to 12 registry keys under the same parent, nearest to the written one first.
fn neighbours(registry: &Registry, file: ConfigFile, reg: &str) -> String {
    let segs: Vec<&str> = reg.split('.').collect();
    let (leaf, parent) = segs.split_last().map_or(("", &[][..]), |(l, p)| (*l, p));
    let parent_path = parent.join(".");
    let mut near: Vec<&str> = Vec::new();
    for key in registry.all().iter().filter(|k| k.file == file) {
        let ks: Vec<&str> = key.path.split('.').collect();
        if ks.len() <= parent.len() || ks[parent.len()] == "*" || near.contains(&ks[parent.len()]) {
            continue;
        }
        if !parent.is_empty() && !path_matches(&ks[..parent.len()].join("."), &parent_path) {
            continue;
        }
        near.push(ks[parent.len()]);
    }
    near.sort_by_key(|n| (distance(leaf, n), *n));
    near.truncate(MAX_NEIGHBOURS);
    if near.is_empty() {
        return "known keys here: (none)".into();
    }
    format!("known keys here: {}", near.join(", "))
}

/// Levenshtein distance over characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}
