//! Conservative call resolution: same file, then imports, then unique exported.

use std::collections::{BTreeMap, BTreeSet, HashMap};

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

// [SOT:index:relations] The typed relations emitted per file: contains, imports, calls, uses-type, implements, tests.
/// The typed edges that start in `f`.
pub(crate) fn relations(f: &FileView<'_>, u: &dyn Universe) -> BTreeSet<Edge> {
    let mut edges = BTreeSet::new();
    let imported = imported_map(f, u);
    let file = format!("f:{}", f.path);
    for s in f.symbols {
        edges.insert(Edge {
            src: file.clone(),
            rel: EdgeKind::Contains,
            dst: s.id.clone(),
            origin: EdgeOrigin::Extracted,
        });
    }
    for im in &f.facts.imports {
        if let Some(dst) = import_destination(f, &im.source, u) {
            edges.insert(Edge {
                src: file.clone(),
                rel: EdgeKind::Imports,
                dst,
                origin: EdgeOrigin::Extracted,
            });
        }
    }
    for ((src, dst), origin) in call_edge_map(f, u, &imported) {
        edges.insert(Edge { src, rel: EdgeKind::Calls, dst, origin });
    }
    for tu in &f.facts.type_uses {
        let Some(idx) = tu.user_idx else { continue };
        let Some(user) = f.symbols.get(idx) else { continue };
        if let Some((target, origin)) = pick_type(f, &tu.name, &imported, u)
            && target.id != user.id
        {
            edges.insert(Edge {
                src: user.id.clone(),
                rel: EdgeKind::UsesType,
                dst: target.id,
                origin,
            });
        }
    }
    for imp in &f.facts.impls {
        let Some((ty, _)) = pick_type(f, &imp.type_name, &imported, u) else {
            continue;
        };
        let Some((tr, origin)) = pick_type(f, &imp.trait_name, &imported, u) else {
            continue;
        };
        if ty.id != tr.id {
            edges.insert(Edge {
                src: ty.id,
                rel: EdgeKind::Implements,
                dst: tr.id,
                origin,
            });
        }
    }
    test_edges(f, u, &imported, &mut edges);
    edges
}

/// The edges whose caller is a symbol of `f`.
pub(crate) fn resolve_file(f: &FileView<'_>, u: &dyn Universe) -> BTreeSet<(String, String)> {
    let imported = imported_map(f, u);
    call_edge_map(f, u, &imported).into_keys().collect()
}

fn call_edge_map(
    f: &FileView<'_>,
    u: &dyn Universe,
    imported: &HashMap<String, Vec<IndexedSym>>,
) -> BTreeMap<(String, String), EdgeOrigin> {
    let mut map = BTreeMap::new();
    for call in &f.facts.calls {
        let Some(idx) = call.caller_idx else { continue };
        let Some(caller) = f.symbols.get(idx) else { continue };
        for (target, origin) in resolve_call(
            f,
            Some(caller),
            &call.name,
            call.recv.as_deref(),
            imported,
            u,
        ) {
            if target.id != caller.id {
                map.entry((caller.id.clone(), target.id))
                    .and_modify(|existing| prefer_origin(origin, existing))
                    .or_insert(origin);
            }
        }
    }
    map
}

fn resolve_call(
    f: &FileView<'_>,
    caller: Option<&IndexedSym>,
    name: &str,
    recv: Option<&str>,
    imported: &HashMap<String, Vec<IndexedSym>>,
    u: &dyn Universe,
) -> Vec<(IndexedSym, EdgeOrigin)> {
    let mut out = Vec::new();
    if let Some(hit) = pick_target(f, caller, name, recv, imported, u) {
        out.push(hit);
    }
    if let Some(type_name) = type_name_from_call(name, recv)
        && let Some(hit) = pick_type(f, type_name, imported, u)
    {
        out.push(hit);
    }
    out
}

fn prefer_origin(new: EdgeOrigin, existing: &mut EdgeOrigin) {
    if new < *existing {
        *existing = new;
    }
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
) -> Option<(IndexedSym, EdgeOrigin)> {
    match one_or_none(types_named(file.symbols.iter().cloned(), name)) {
        Ok(Some(s)) => return Some((s, EdgeOrigin::Extracted)),
        Err(()) => return None,
        Ok(None) => {}
    }
    let from_imports: Vec<IndexedSym> = imported
        .get(name)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.kind.is_named_type())
        .collect();
    match one_or_none(from_imports) {
        Ok(Some(s)) => return Some((s, EdgeOrigin::Extracted)),
        Err(()) => return None,
        Ok(None) => {}
    }
    one_or_none(types_named(u.exported_named(name).into_iter(), name))
        .ok()
        .flatten()
        .map(|s| (s, EdgeOrigin::Inferred))
}

fn import_destination(f: &FileView<'_>, spec: &str, u: &dyn Universe) -> Option<String> {
    if let Some(path) = resolve_module(f.path, f.lang, spec, u)
        && u.has_path(&path)
    {
        return Some(format!("f:{path}"));
    }
    package_name(f.lang, spec, u).map(|name| format!("pkg:{name}"))
}

fn package_name(lang: Lang, spec: &str, u: &dyn Universe) -> Option<String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    match lang {
        Lang::Rust => {
            let first = spec.split("::").find(|s| !s.is_empty())?;
            if matches!(first, "crate" | "self" | "super" | "std" | "core" | "alloc") {
                return None;
            }
            if repo_module(first, u) {
                return None;
            }
            Some(first.to_string())
        }
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
            if spec.starts_with('.') || spec.starts_with('/') {
                None
            } else {
                Some(spec.to_string())
            }
        }
        Lang::Python => {
            let name = spec.trim_start_matches('.');
            if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            }
        }
        Lang::Go => Some(spec.trim_matches('"').to_string()),
    }
}

fn repo_module(name: &str, u: &dyn Universe) -> bool {
    if u.has_path(&format!("src/{name}.rs"))
        || u.has_path(&format!("src/{name}/mod.rs"))
        || u.has_path(&format!("src/{name}/lib.rs"))
    {
        return true;
    }
    u.paths_with_ext(".rs").iter().any(|p| {
        p.ends_with(&format!("/{name}.rs"))
            || p.ends_with(&format!("/{name}/mod.rs"))
            || p.ends_with(&format!("/{name}/lib.rs"))
    })
}

fn test_edges(
    f: &FileView<'_>,
    u: &dyn Universe,
    imported: &HashMap<String, Vec<IndexedSym>>,
    edges: &mut BTreeSet<Edge>,
) {
    let tests = &f.facts.tests;
    for (i, test) in tests.iter().enumerate() {
        let src = match test.symbol_idx {
            Some(idx) => match f.symbols.get(idx) {
                Some(sym) => sym.id.clone(),
                None => continue,
            },
            None => format!("{}#{}", f.path, test.name),
        };
        let mut targets: BTreeMap<String, EdgeOrigin> = BTreeMap::new();
        if let Some(idx) = test.symbol_idx {
            for call in &f.facts.calls {
                if call.caller_idx != Some(idx) {
                    continue;
                }
                for (target, origin) in resolve_call(
                    f,
                    f.symbols.get(idx),
                    &call.name,
                    call.recv.as_deref(),
                    imported,
                    u,
                ) {
                    if target.id != src {
                        targets
                            .entry(target.id)
                            .and_modify(|existing| prefer_origin(origin, existing))
                            .or_insert(origin);
                    }
                }
            }
        } else {
            let next_line = tests.get(i + 1).map(|t| t.start_line);
            for call in &f.facts.calls {
                if call.caller_idx.is_some()
                    || call.line < test.start_line
                    || next_line.is_some_and(|n| call.line >= n)
                {
                    continue;
                }
                for (target, origin) in resolve_call(
                    f,
                    None,
                    &call.name,
                    call.recv.as_deref(),
                    imported,
                    u,
                ) {
                    if target.id != src {
                        targets
                            .entry(target.id)
                            .and_modify(|existing| prefer_origin(origin, existing))
                            .or_insert(origin);
                    }
                }
            }
        }
        for name in test_name_candidates(&test.name, f.lang) {
            if let Some(target) = name_linked_target(f, &name, u)
                && target.id != src
            {
                let origin = if targets.contains_key(&target.id) {
                    EdgeOrigin::Extracted
                } else {
                    EdgeOrigin::Inferred
                };
                targets.insert(target.id, origin);
            }
        }
        for (dst, origin) in targets {
            edges.insert(Edge { src: src.clone(), rel: EdgeKind::Tests, dst, origin });
        }
    }
}

fn test_name_candidates(name: &str, lang: Lang) -> Vec<String> {
    match lang {
        Lang::Go => name
            .strip_prefix("Test")
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
        Lang::Rust | Lang::TypeScript | Lang::Tsx | Lang::JavaScript | Lang::Python => name
            .strip_prefix("test_")
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
    }
}

fn name_linked_target(f: &FileView<'_>, name: &str, u: &dyn Universe) -> Option<IndexedSym> {
    let local: Vec<IndexedSym> = f.symbols.iter().filter(|s| s.name == name).cloned().collect();
    match one_or_none(local) {
        Ok(Some(s)) => return Some(s),
        Err(()) => return None,
        Ok(None) => {}
    }
    one_or_none(u.exported_named(name)).ok().flatten()
}

fn types_named<I>(syms: I, name: &str) -> Vec<IndexedSym>
where
    I: Iterator<Item = IndexedSym>,
{
    syms.filter(|s| s.name == name && s.kind.is_named_type()).collect()
}

// [SOT:index:edge-origin] Extracted when the file's own text settles the target; inferred when a rule picks it.
fn pick_target(
    file: &FileView<'_>,
    caller: Option<&IndexedSym>,
    name: &str,
    recv: Option<&str>,
    imported: &HashMap<String, Vec<IndexedSym>>,
    u: &dyn Universe,
) -> Option<(IndexedSym, EdgeOrigin)> {
    // Rule 1: same file.
    match one_or_none(same_file(file, caller, name, recv)) {
        Ok(Some(s)) => return Some((s, EdgeOrigin::Extracted)),
        Err(()) => return None, // ambiguous at this rule: stop
        Ok(None) => {}
    }
    // Rule 2: a fully qualified path in the file's own text.
    if file.lang == Lang::Rust
        && let Some(r) = recv
        && r.contains("::")
        && !matches!(r, "self" | "Self")
    {
        match qualified_rust_target(file, name, r, u) {
            Ok(Some(s)) => return Some((s, EdgeOrigin::Extracted)),
            Err(()) => return None,
            Ok(None) => {}
        }
    }
    // Rule 3: imports (call name is a local import, or recv is).
    match one_or_none(import_targets(name, recv, imported)) {
        Ok(Some(s)) => return Some((s, EdgeOrigin::Extracted)),
        Err(()) => return None,
        Ok(None) => {}
    }
    // Rule 4: unique exported, only when recv is absent.
    if recv.is_some() {
        return None;
    }
    one_or_none(u.exported_named(name)).ok().flatten().map(|s| (s, EdgeOrigin::Inferred))
}

fn qualified_rust_target(
    file: &FileView<'_>,
    name: &str,
    recv: &str,
    u: &dyn Universe,
) -> Result<Option<IndexedSym>, ()> {
    let Some(path) = resolve_rust(file.path, recv, u) else {
        return Ok(None);
    };
    if !u.has_path(&path) {
        return Ok(None);
    }
    let hits: Vec<IndexedSym> = u
        .exported_in(&path)
        .into_iter()
        .filter(|s| s.name == name)
        .collect();
    one_or_none(hits)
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
    caller: Option<&IndexedSym>,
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
                    && caller.is_some_and(|c| {
                        container(&s.qualified, file.lang) == container(&c.qualified, file.lang)
                    })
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
