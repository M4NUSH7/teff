//! Global-then-project merge with a source per leaf, and the helpers every file parser
//! shares: unknown-key detection and line/column from a byte offset.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::ConfigError;
use super::layers::{LayerKind, Origin, Span};

/// One settings file as a JSON object, unknown keys already removed.
pub(crate) struct Layer {
    pub path: PathBuf,
    pub value: Value,
    pub kind: LayerKind,
    /// Position of each key by dotted path; empty for JSON and session layers.
    pub spans: BTreeMap<String, Span>,
    pub directives: Directives,
    /// Shown as the source instead of the path (the session layer, a preset).
    pub label: Option<String>,
}

impl Layer {
    pub fn new(kind: LayerKind, path: PathBuf, value: Value) -> Self {
        Self {
            path,
            value,
            kind,
            spans: BTreeMap::new(),
            directives: Directives::default(),
            label: None,
        }
    }

    fn source(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| normalise_path(&self.path).display().to_string())
    }

    fn origin(&self, rel: &str) -> Origin {
        let file = matches!(self.kind, LayerKind::Global | LayerKind::Project | LayerKind::Preset)
            .then(|| normalise_path(&self.path));
        let span = self.spans.get(rel);
        Origin {
            layer: self.kind,
            file,
            line: span.map(|s| s.line),
            col: span.map(|s| s.col),
        }
    }
}

/// The `[merge]` table of one file: paths are relative to that file.
#[derive(Clone, Debug, Default)]
pub(crate) struct Directives {
    /// Arrays that append to the lower result instead of replacing it.
    pub append: Vec<String>,
    /// Values dropped from the lower result's array.
    pub remove: Vec<(String, Vec<Value>)>,
    /// Tables that replace the lower table instead of merging into it.
    pub replace: Vec<String>,
}

/// The merged object, the source and origin of every leaf, and what the directives could not do.
pub(crate) struct Merged {
    pub value: Value,
    pub sources: BTreeMap<String, String>,
    pub origins: BTreeMap<String, Origin>,
    pub warnings: Vec<String>,
}

/// Normalises path separators to the platform's standard style so that slashes are never mixed.
pub(crate) fn normalise_path(path: &Path) -> PathBuf {
    path.components().collect()
}

/// Keys an earlier version read or wrote itself, of both file kinds: ignored in a file without a warning.
pub(crate) const REMOVED_KEYS: [&str; 4] =
    ["memory.unfiltered_max", "policy.default_enforce", "repo.pr_title", "repo.pr_body"];

/// A parsed settings file and what validation found that is not an error.
pub(crate) struct Parsed {
    pub value: Value,
    /// Dotted paths of keys the typed schema does not know; already removed from `value`.
    pub unknown: Vec<String>,
    /// `permissions.mode = "yolo"` was found and replaced by `manual`.
    pub yolo: bool,
    /// Model overrides setting only price_input or only price_output: (target, rate_name).
    pub single_rate_models: Vec<(String, &'static str)>,
    /// Values `rules` refused, removed from `value`: (dotted key, message).
    pub refused: Vec<(String, String)>,
    /// Removed keys found in the file, already dropped from `value`: (dotted key, what happens to it).
    pub deprecated: Vec<(String, String)>,
}

impl Parsed {
    pub fn warnings(&self, path: &Path) -> Vec<String> {
        let path = normalise_path(path);
        let p = path.display();
        let mut out: Vec<String> = self
            .unknown
            .iter()
            .filter(|k| !REMOVED_KEYS.contains(&k.as_str()))
            .map(|k| format!("unknown key {k} in {p}"))
            .collect();
        if self.yolo {
            out.push(format!(
                "permissions.mode = \"yolo\" in {p} is refused; yolo is set per project with /mode, \
                 using manual",
            ));
        }
        for (key, message) in &self.refused {
            if key.ends_with(".key_env") {
                out.push(message.clone());
            } else {
                out.push(format!("{message}; {key} in {p} is ignored and the default applies"));
            }
        }
        for (key, note) in &self.deprecated {
            out.push(format!("{key} in {p} {note}"));
        }
        for (target, rate) in &self.single_rate_models {
            out.push(format!(
                "model override {target} in {p} sets only {rate}; both price_input and price_output are required",
            ));
        }
        out
    }
}

/// Merges layers in order: tables merge, scalars and arrays replace, `concat` and `append` arrays join.
/// `base` holds the built-in defaults; a `remove` or `append` aimed at a key no layer set yet acts on its default.
pub(crate) fn merge(layers: &[Layer], concat: &[&str], prefix: &str, base: &Value) -> Merged {
    let mut out = Value::Object(Map::new());
    let mut m = Merged {
        value: Value::Null,
        sources: BTreeMap::new(),
        origins: BTreeMap::new(),
        warnings: Vec::new(),
    };
    for layer in layers {
        let source = layer.source();
        for (path, values) in &layer.directives.remove {
            let seeded = seed_default(&mut out, base, path);
            match get_path_mut(&mut out, path) {
                Some(Value::Array(a)) => {
                    a.retain(|v| !values.contains(v));
                    if seeded {
                        let mut cx = Cx { prefix, source: source.clone(), layer, sources: &mut m.sources, origins: &mut m.origins };
                        cx.set(path);
                    }
                }
                Some(_) => m.warnings.push(format!(
                    "merge.remove names {path} in {source}, which is not a list; ignored"
                )),
                None => {}
            }
        }
        for path in &layer.directives.append {
            if get_path(&layer.value, path).is_some() {
                seed_default(&mut out, base, path);
            }
        }
        let mut value = layer.value.clone();
        let mut cx = Cx {
            prefix,
            source,
            layer,
            sources: &mut m.sources,
            origins: &mut m.origins,
        };
        for path in &layer.directives.replace {
            if let Some(v) = remove_path(&mut value, path) {
                cx.record(&v, path);
                set_path(&mut out, path, v);
            }
        }
        let mut all: Vec<&str> = concat.to_vec();
        all.extend(layer.directives.append.iter().map(String::as_str));
        merge_into(&mut out, &value, "", &all, &mut cx);
    }
    m.value = out;
    m
}

/// Copies the default at `path` into `out` when no layer set it yet; true when it did.
fn seed_default(out: &mut Value, base: &Value, path: &str) -> bool {
    if get_path(out, path).is_some() {
        return false;
    }
    match get_path(base, path) {
        Some(v) => {
            set_path(out, path, v.clone());
            true
        }
        None => false,
    }
}

struct Cx<'a> {
    prefix: &'a str,
    source: String,
    layer: &'a Layer,
    sources: &'a mut BTreeMap<String, String>,
    origins: &'a mut BTreeMap<String, Origin>,
}

impl Cx<'_> {
    fn record(&mut self, v: &Value, rel: &str) {
        match v {
            Value::Object(m) if !m.is_empty() => {
                for (k, v) in m {
                    self.record(v, &join(rel, k));
                }
            }
            _ => self.set(rel),
        }
    }

    fn set(&mut self, rel: &str) {
        let path = join(self.prefix, rel);
        self.sources.insert(path.clone(), self.source.clone());
        self.origins.insert(path, self.layer.origin(rel));
    }
}

fn merge_into(dst: &mut Value, src: &Value, rel: &str, concat: &[&str], cx: &mut Cx<'_>) {
    let (Value::Object(d), Value::Object(s)) = (dst, src) else {
        return;
    };
    for (k, v) in s {
        let rel_path = join(rel, k);
        match (d.get_mut(k), v) {
            (Some(existing @ Value::Object(_)), Value::Object(_)) => {
                merge_into(existing, v, &rel_path, concat, cx);
            }
            (Some(Value::Array(a)), Value::Array(b)) if concat.contains(&rel_path.as_str()) => {
                a.extend(b.iter().cloned());
                let path = join(cx.prefix, &rel_path);
                let joined = match cx.sources.get(&path) {
                    Some(prev) => format!("{prev} + {}", cx.source),
                    None => cx.source.clone(),
                };
                cx.sources.insert(path.clone(), joined);
                cx.origins.insert(path, cx.layer.origin(&rel_path));
            }
            _ => {
                cx.record(v, &rel_path);
                d.insert(k.clone(), v.clone());
            }
        }
    }
}

/// The value at a dotted path of nested objects.
pub(crate) fn get_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |cur, seg| cur.as_object()?.get(seg))
}

pub(crate) fn get_path_mut<'a>(v: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    path.split('.').try_fold(v, |cur, seg| cur.as_object_mut()?.get_mut(seg))
}

/// Sets the value at a dotted path, creating the objects on the way.
pub(crate) fn set_path(v: &mut Value, path: &str, value: Value) {
    let mut cur = v;
    let mut segs = path.split('.').peekable();
    while let Some(seg) = segs.next() {
        if !cur.is_object() {
            *cur = Value::Object(Map::new());
        }
        let obj = cur.as_object_mut().expect("made an object above");
        if segs.peek().is_none() {
            obj.insert(seg.to_string(), value);
            return;
        }
        cur = obj
            .entry(seg.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
}

/// Removes and returns the value at a dotted path.
pub(crate) fn remove_path(v: &mut Value, path: &str) -> Option<Value> {
    let (parent, last) = match path.rsplit_once('.') {
        Some((p, l)) => (get_path_mut(v, p)?, l),
        None => (v, path),
    };
    parent.as_object_mut()?.shift_remove(last)
}

/// Removes every value whose path matches `segs`, where `*` stands for any one segment.
pub(crate) fn remove_pattern(v: &mut Value, segs: &[&str]) {
    let Some((first, rest)) = segs.split_first() else { return };
    let Value::Object(m) = v else { return };
    if rest.is_empty() {
        if *first == "*" {
            m.clear();
        } else {
            m.shift_remove(*first);
        }
        return;
    }
    if *first == "*" {
        for child in m.values_mut() {
            remove_pattern(child, rest);
        }
    } else if let Some(child) = m.get_mut(*first) {
        remove_pattern(child, rest);
    }
}

/// The source of a leaf: its own entry, else the nearest ancestor's (an empty table set by a file).
pub(crate) fn source_of<'a>(sources: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    let mut k = key;
    loop {
        if let Some(s) = sources.get(k) {
            return Some(s);
        }
        k = &k[..k.rfind('.')?];
    }
}

/// Every leaf as `(dotted path, value)`: non-empty objects recurse, everything else is a leaf.
pub(crate) fn flatten(v: &Value, prefix: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    flatten_into(v, prefix, &mut out);
    out
}

fn flatten_into(v: &Value, path: &str, out: &mut Vec<(String, Value)>) {
    match v {
        Value::Object(m) if !m.is_empty() => {
            for (k, v) in m {
                flatten_into(v, &join(path, k), out);
            }
        }
        _ => out.push((path.to_string(), v.clone())),
    }
}

pub(crate) fn remove_keys(v: &mut Value, keys: &[&str]) {
    if let Value::Object(m) = v {
        for k in keys {
            m.shift_remove(*k);
        }
    }
}

/// Removes from `input` every key that `known` (the typed value serialised back) lacks and
/// returns their dotted paths. Arrays are compared element by element.
pub(crate) fn strip_unknown(input: &mut Value, known: &Value) -> Vec<String> {
    let mut out = Vec::new();
    strip_into(input, known, "", &mut out);
    out
}

fn strip_into(input: &mut Value, known: &Value, path: &str, out: &mut Vec<String>) {
    match (input, known) {
        (Value::Object(i), Value::Object(k)) => {
            i.retain(|key, v| {
                let p = join(path, key);
                match k.get(key) {
                    Some(kv) => {
                        strip_into(v, kv, &p, out);
                        true
                    }
                    None => {
                        out.push(p);
                        false
                    }
                }
            });
        }
        (Value::Array(i), Value::Array(k)) => {
            for (n, (iv, kv)) in i.iter_mut().zip(k).enumerate() {
                strip_into(iv, kv, &format!("{path}[{n}]"), out);
            }
        }
        _ => {}
    }
}

pub(crate) fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_string()
    } else {
        format!("{a}.{b}")
    }
}

/// A parse error at a byte offset of `text`, as file, 1-based line and column.
pub(crate) fn parse_error(path: &Path, text: &str, offset: usize, message: &str) -> ConfigError {
    let offset = offset.min(text.len());
    let before = &text[..text.floor_char_boundary(offset)];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    ConfigError::Parse {
        path: normalise_path(path),
        line,
        column,
        message: message.trim().to_string(),
    }
}

#[cfg(test)]
mod path_tests {
    use std::path::Path;

    use super::normalise_path;

    #[test]
    fn mixed_separators_become_one_style() {
        let mixed = Path::new("home/config").join("file.toml");
        let s = normalise_path(&mixed).display().to_string();
        assert!(
            !(s.contains('/') && s.contains('\\')),
            "mixed separators in {s}"
        );
    }
}
