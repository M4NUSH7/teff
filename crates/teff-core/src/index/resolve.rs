//! Conservative call resolution: same file, then imports, then unique exported.

use std::collections::{BTreeSet, HashMap};

use super::edge::{Edge, EdgeKind, EdgeOrigin};
use super::extract::FileFacts;
use super::lang::{Lang, SymbolKind};

#[derive(Clone, Debug)]
pub(crate) struct IndexedSym {
    pub id: String,
    pub name: String,
    pub qualified: String,
    pub kind: SymbolKind,
    pub exported: bool,
}

pub(crate) struct FileView<'a> {
    pub path: &'a str,
    pub lang: Lang,
    pub symbols: &'a [IndexedSym],
    pub facts: &'a FileFacts,
}

/// What resolving one file may ask about the rest of the index.
pub(crate) trait Universe {
    fn has_path(&self, path: &str) -> bool;
    /// Every indexed path ending in `ext`.
    fn paths_with_ext(&self, ext: &str) -> Vec<String>;
    /// Every indexed path whose parent directory is `dir`.
    fn paths_in_dir(&self, dir: &str) -> Vec<String>;
    /// The exported symbols of one file.
    fn exported_in(&self, path: &str) -> Vec<IndexedSym>;
    /// The exported symbols with this name, in any file.
    fn exported_named(&self, name: &str) -> Vec<IndexedSym>;
}

/// The whole index held in memory.
struct MemUniverse<'a> {
    by_path: HashMap<&'a str, &'a FileView<'a>>,
    exported: HashMap<String, Vec<IndexedSym>>,
}

impl Universe for MemUniverse<'_> {
    fn has_path(&self, path: &str) -> bool {
        self.by_path.contains_key(path)
    }

    fn paths_with_ext(&self, ext: &str) -> Vec<String> {
        self.by_path
            .keys()
            .filter(|p| p.ends_with(ext))
            .map(|p| (*p).to_string())
            .collect()
    }

    fn paths_in_dir(&self, dir: &str) -> Vec<String> {
        self.by_path
            .keys()
            .filter(|p| parent_dir(p) == dir)
            .map(|p| (*p).to_string())
            .collect()
    }

    fn exported_in(&self, path: &str) -> Vec<IndexedSym> {
        self.by_path
            .get(path)
            .map(|f| f.symbols.iter().filter(|s| s.exported).cloned().collect())
            .unwrap_or_default()
    }

    fn exported_named(&self, name: &str) -> Vec<IndexedSym> {
        self.exported.get(name).cloned().unwrap_or_default()
    }
}

fn in_memory<'a>(files: &'a [FileView<'a>]) -> MemUniverse<'a> {
    let by_path: HashMap<&str, &FileView<'_>> = files.iter().map(|f| (f.path, f)).collect();
    let mut exported: HashMap<String, Vec<IndexedSym>> = HashMap::new();
    for f in files {
        for s in f.symbols.iter().filter(|s| s.exported) {
            exported.entry(s.name.clone()).or_default().push(s.clone());
        }
    }
    MemUniverse { by_path, exported }
}

/// Edges as (caller, callee) pairs. No self-edges. Set semantics.
pub(crate) fn resolve(files: &[FileView<'_>]) -> BTreeSet<(String, String)> {
    let universe = in_memory(files);
    let mut edges = BTreeSet::new();
    for f in files {
        edges.extend(resolve_file(f, &universe));
    }
    edges
}

/// [`relations`] over files held in memory.
pub(crate) fn relations_all(files: &[FileView<'_>]) -> BTreeSet<Edge> {
    let universe = in_memory(files);
    files.iter().flat_map(|f| relations(f, &universe)).collect()
}

/// The typed edges that start in `f`; only calls until the other kinds are read.
pub(crate) fn relations(f: &FileView<'_>, u: &dyn Universe) -> BTreeSet<Edge> {
    resolve_file(f, u)
        .into_iter()
        .map(|(src, dst)| Edge { src, rel: EdgeKind::Calls, dst, origin: EdgeOrigin::Extracted })
        .collect()
}

/// The edges whose caller is a symbol of `f`.
pub(crate) fn resolve_file(f: &FileView<'_>, u: &dyn Universe) -> BTreeSet<(String, String)> {
    let mut edges = BTreeSet::new();
    let imported = imported_map(f, u);
    for call in &f.facts.calls {
        let Some(idx) = call.caller_idx else { continue };
        let Some(caller) = f.symbols.get(idx) else {
            continue;
        };
        let recv = call.recv.as_deref();
        if let Some(target) = pick_target(f, caller, &call.name, recv, &imported, u)
            && target.id != caller.id
        {
            edges.insert((caller.id.clone(), target.id));
        }
        // Scoped T::f / T.f, or constructor T(...): also an edge to type T.
        if let Some(type_name) = type_name_from_call(&call.name, recv)
            && let Some(ty) = pick_type(f, type_name, &imported, u)
            && ty.id != caller.id
        {
            edges.insert((caller.id.clone(), ty.id));
        }
    }
    edges
}

fn type_name_from_call<'a>(name: &'a str, recv: Option<&'a str>) -> Option<&'a str> {
    match recv {
        Some("self" | "this" | "Self") => None,
        Some(r) => Some(last_ident(r)),
        None => Some(name),
    }
}

/// The last `::` or `.` segment of a receiver.
pub(crate) fn last_ident(s: &str) -> &str {
    let s = s.trim();
    let after_colons = s.rsplit("::").next().unwrap_or(s);
    after_colons.rsplit('.').next().unwrap_or(after_colons).trim()
}

fn pick_type(
    file: &FileView<'_>,
    name: &str,
    imported: &HashMap<String, Vec<IndexedSym>>,
    u: &dyn Universe,
) -> Option<IndexedSym> {
    match one_or_none(types_named(file.symbols.iter().cloned(), name)) {
        Ok(Some(s)) => return Some(s),
        Err(()) => return None,
        Ok(None) => {}
    }
    match one_or_none(
        imported
            .get(name)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.kind.is_named_type())
            .collect(),
    ) {
        Ok(Some(s)) => return Some(s),
        Err(()) => return None,
        Ok(None) => {}
    }
    one_or_none(types_named(u.exported_named(name).into_iter(), name)).unwrap_or_default()
}

fn types_named<I>(syms: I, name: &str) -> Vec<IndexedSym>
where
    I: Iterator<Item = IndexedSym>,
{
    syms.filter(|s| s.name == name && s.kind.is_named_type()).collect()
}

fn pick_target(
    file: &FileView<'_>,
    caller: &IndexedSym,
    name: &str,
    recv: Option<&str>,
    imported: &HashMap<String, Vec<IndexedSym>>,
    u: &dyn Universe,
) -> Option<IndexedSym> {
    // Rule 1: same file.
    match one_or_none(same_file(file, caller, name, recv)) {
        Ok(Some(s)) => return Some(s),
        Err(()) => return None, // ambiguous at this rule: stop
        Ok(None) => {}
    }
    // Rule 2: imports (call name is a local import, or recv is).
    match one_or_none(import_targets(name, recv, imported)) {
        Ok(Some(s)) => return Some(s),
        Err(()) => return None,
        Ok(None) => {}
    }
    // Rule 3: unique exported, only when recv is absent.
    if recv.is_some() {
        return None;
    }
    one_or_none(u.exported_named(name)).unwrap_or_default()
}

fn one_or_none(cands: Vec<IndexedSym>) -> Result<Option<IndexedSym>, ()> {
    let mut seen = BTreeSet::new();
    let mut uniq = Vec::new();
    for c in cands {
        if seen.insert(c.id.clone()) {
            uniq.push(c);
        }
    }
    match uniq.len() {
        0 => Ok(None),
        1 => Ok(uniq.pop()),
        _ => Err(()),
    }
}

fn same_file(
    file: &FileView<'_>,
    caller: &IndexedSym,
    name: &str,
    recv: Option<&str>,
) -> Vec<IndexedSym> {
    let selfish = recv.is_some_and(|r| matches!(r, "self" | "this" | "Self"));
    file.symbols
        .iter()
        .filter(|s| s.name == name)
        .filter(|s| {
            if selfish {
                s.kind == SymbolKind::Method
                    && container(&s.qualified, file.lang) == container(&caller.qualified, file.lang)
            } else {
                true
            }
        })
        .cloned()
        .collect()
}

fn container(qualified: &str, lang: Lang) -> String {
    let sep = lang.qualifier();
    match qualified.rsplit_once(sep) {
        Some((c, _)) => c.to_string(),
        None => String::new(),
    }
}

fn import_targets(
    name: &str,
    recv: Option<&str>,
    imported: &HashMap<String, Vec<IndexedSym>>,
) -> Vec<IndexedSym> {
    if let Some(v) = imported.get(name) {
        return v.clone();
    }
    if let Some(r) = recv
        && let Some(v) = imported.get(r)
    {
        return v.iter().filter(|s| s.name == name).cloned().collect();
    }
    Vec::new()
}

fn imported_map(f: &FileView<'_>, u: &dyn Universe) -> HashMap<String, Vec<IndexedSym>> {
    let mut map: HashMap<String, Vec<IndexedSym>> = HashMap::new();
    for im in &f.facts.imports {
        let Some(target_path) = resolve_module(f.path, f.lang, &im.source, u) else {
            continue;
        };
        if !u.has_path(&target_path) {
            continue;
        }
        let exported = u.exported_in(&target_path);
        for (imported, local) in &im.names {
            if imported == "*" {
                for s in &exported {
                    map.entry(s.name.clone()).or_default().push(s.clone());
                }
                map.entry(local.clone())
                    .or_default()
                    .extend(exported.iter().cloned());
                continue;
            }
            let hits: Vec<IndexedSym> = exported
                .iter()
                .filter(|s| s.name == *imported)
                .cloned()
                .collect();
            if !hits.is_empty() {
                map.entry(local.clone()).or_default().extend(hits);
            }
        }
        // Go/Python `import pkg`: the local name is the module, used as a receiver.
        if matches!(f.lang, Lang::Go | Lang::Python) && im.names.len() == 1 {
            let local = &im.names[0].1;
            map.entry(local.clone())
                .or_default()
                .extend(exported.iter().cloned());
        }
    }
    map
}

fn resolve_module(from: &str, lang: Lang, spec: &str, u: &dyn Universe) -> Option<String> {
    match lang {
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => resolve_js(from, spec, u),
        Lang::Python => resolve_python(from, spec, u),
        Lang::Rust => resolve_rust(from, spec, u),
        Lang::Go => resolve_go(spec, u),
    }
}

const JS_EXTS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

fn resolve_js(from: &str, spec: &str, u: &dyn Universe) -> Option<String> {
    if !spec.starts_with('.') {
        return None;
    }
    let dir = parent_dir(from);
    let stripped = strip_known_ext(spec);
    let base = posix_join(&dir, stripped);
    js_candidates(&base)
        .into_iter()
        .find(|cand| u.has_path(cand.as_str()))
}

fn js_candidates(base: &str) -> Vec<String> {
    let mut v = Vec::new();
    for ext in JS_EXTS {
        v.push(format!("{base}{ext}"));
    }
    for ext in JS_EXTS {
        v.push(format!("{base}/index{ext}"));
    }
    v
}

fn strip_known_ext(spec: &str) -> &str {
    for ext in JS_EXTS {
        if let Some(stripped) = spec.strip_suffix(ext) {
            return stripped;
        }
    }
    spec
}

fn resolve_python(from: &str, spec: &str, u: &dyn Universe) -> Option<String> {
    let dots = spec.chars().take_while(|c| *c == '.').count();
    let rest = &spec[dots..];
    let mut dir = if dots == 0 {
        String::new()
    } else {
        let mut d = parent_dir(from);
        for _ in 1..dots {
            d = parent_dir(&d);
        }
        d
    };
    if !rest.is_empty() {
        let segs = rest.replace('.', "/");
        dir = if dir.is_empty() {
            segs
        } else {
            format!("{dir}/{segs}")
        };
    }
    [
        format!("{dir}.py"),
        format!("{dir}.pyi"),
        format!("{dir}/__init__.py"),
        format!("{dir}/__init__.pyi"),
    ]
    .into_iter()
    .find(|cand| u.has_path(cand.as_str()))
}

fn resolve_rust(from: &str, spec: &str, u: &dyn Universe) -> Option<String> {
    let mut segs: Vec<&str> = spec.split("::").filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return None;
    }
    let mut dir = match segs[0] {
        "crate" => {
            segs.remove(0);
            crate_src().to_string()
        }
        "self" => {
            segs.remove(0);
            module_dir(from)
        }
        "super" => {
            let mut n = 0;
            while segs.first() == Some(&"super") {
                segs.remove(0);
                n += 1;
            }
            let mut d = module_dir(from);
            for _ in 0..n {
                d = parent_dir(&d);
            }
            d
        }
        _ => crate_src().to_string(),
    };
    for seg in segs {
        dir = if dir.is_empty() {
            seg.to_string()
        } else {
            format!("{dir}/{seg}")
        };
    }
    [
        format!("{dir}.rs"),
        format!("{dir}/mod.rs"),
        format!("{dir}/lib.rs"),
    ]
    .into_iter()
    .find(|cand| u.has_path(cand.as_str()))
}

fn crate_src() -> &'static str {
    "src"
}

fn module_dir(from: &str) -> String {
    if from.ends_with("/mod.rs") || from.ends_with("/lib.rs") || from.ends_with("/main.rs") {
        parent_dir(from)
    } else if let Some((dir, stem)) = from.rsplit_once('/') {
        let stem = stem.trim_end_matches(".rs");
        format!("{dir}/{stem}")
    } else {
        from.trim_end_matches(".rs").to_string()
    }
}

fn resolve_go(spec: &str, u: &dyn Universe) -> Option<String> {
    let spec = spec.trim_matches('"');
    let last = spec.rsplit('/').next().unwrap_or(spec);
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for path in u.paths_with_ext(".go") {
        let dir = parent_dir(&path);
        // A root-level file's directory is "", which no import path names.
        if !dir.is_empty() && (dir == last || dir.ends_with(&format!("/{last}")) || spec.ends_with(&dir)) {
            dirs.insert(dir);
        }
    }
    if dirs.len() != 1 {
        return None;
    }
    let dir = dirs.iter().next()?.clone();
    // Any file in that directory is the package; pick the first exported-bearing path
    // so lookup uses the package as a whole. Resolution maps to one file; we pick
    // the lexicographically first.
    let mut hits = u.paths_in_dir(&dir);
    hits.sort();
    hits.into_iter().next()
}

fn parent_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((d, _)) => d.to_string(),
        None => String::new(),
    }
}

fn posix_join(dir: &str, spec: &str) -> String {
    let combined = if dir.is_empty() {
        spec.to_string()
    } else {
        format!("{dir}/{spec}")
    };
    normalize_posix(&combined)
}

fn normalize_posix(p: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let _ = stack.pop();
            }
            s => stack.push(s),
        }
    }
    stack.join("/")
}
