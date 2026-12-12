//! Layered configuration: built-in, preset, global, project and session layers with provenance.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use serde_json::Value;

use super::merge::{self, Layer as MergeLayer, Merged, get_path, normalise_path};
use super::rules::{self, ValueKind};
use super::schema::{Enforce, Key, Registry, Strict, presets};
use super::workflow::{self, LayerFile};
use super::workflow_file::{self, FileOrigin};
use super::{Config, ConfigError, Result, TeffHome, Workflow, config, read_optional, to_json, trust};

/// A position in a config file, 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub line: u32,
    pub col: u32,
}

/// Where a layer comes from, lowest to highest precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LayerKind {
    #[default]
    Builtin,
    Preset,
    Global,
    Project,
    Session,
}

impl LayerKind {
    /// The word `teff config --origin` prints.
    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Preset => "preset",
            Self::Global => "global",
            Self::Project => "project",
            Self::Session => "session",
        }
    }
}

/// The layer and position a value came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Origin {
    pub layer: LayerKind,
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

impl Origin {
    /// `<layer> <file>:<line>`, the file and line left out when the layer has none.
    pub fn describe(&self) -> String {
        let mut out = self.layer.label().to_string();
        if let Some(file) = &self.file {
            out.push_str(&format!(" {}", file.display()));
            if let Some(line) = self.line {
                out.push_str(&format!(":{line}"));
            }
        }
        out
    }
}

/// One parsed layer; keys are unified: `config.toml` keys as they are, workflow keys under `workflow.`.
#[derive(Debug, Clone)]
pub struct Layer {
    pub kind: LayerKind,
    pub file: Option<PathBuf>,
    pub table: toml::Table,
    pub spans: BTreeMap<String, Span>,
}

/// The merged view of every layer with the origin of each key.
#[derive(Debug, Clone, Default)]
pub struct Layered {
    pub layers: Vec<Layer>,
    /// Load warnings (unknown keys, ignored locks).
    pub warnings: Vec<String>,
    /// Notes that are not warnings: a version 1 file was read.
    pub notes: Vec<String>,
    merged: toml::Table,
    builtin: toml::Table,
    origins: BTreeMap<String, Origin>,
    builtin_origin: Origin,
}

impl Layered {
    /// The effective value of `key` and its origin; `workflow.roles.<r>` is `workflow.agents.<r>.models`.
    pub fn get(&self, key: &str) -> Option<(&toml::Value, &Origin)> {
        let key = canonical_key(key);
        if let Some(v) = lookup(&self.merged, &key) {
            return Some((v, nearest(&self.origins, &key).unwrap_or(&self.builtin_origin)));
        }
        lookup(&self.builtin, &key).map(|v| (v, &self.builtin_origin))
    }
}

/// The workflow file format found in a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Toml,
    Json,
}

static SESSION_OVERRIDES: OnceLock<Vec<(String, String)>> = OnceLock::new();

/// Records `--set key=value` pairs for the whole process; the first call wins.
pub fn set_session_overrides(pairs: Vec<(String, String)>) {
    let _ = SESSION_OVERRIDES.set(pairs);
}

/// The `--set` pairs recorded at start, empty when none.
pub fn session_overrides() -> &'static [(String, String)] {
    SESSION_OVERRIDES.get().map(Vec::as_slice).unwrap_or(&[])
}

/// The workflow file in `dir`: `workflow.toml` when present, else `workflow.json`.
pub fn workflow_path(dir: &Path) -> (PathBuf, Format) {
    let toml = normalise_path(&dir.join("workflow.toml"));
    if toml.exists() {
        return (toml, Format::Toml);
    }
    (normalise_path(&dir.join("workflow.json")), Format::Json)
}

static BUILTIN_REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::builtin);

/// The registry the loader checks locks and trust keys against.
pub(crate) fn builtin_registry() -> &'static Registry {
    &BUILTIN_REGISTRY
}

// [SOT:cfg:layers] Layer order, merge directives and provenance (S1).
pub fn load_layers(home: &TeffHome, root: &Path, session: &[(String, String)]) -> Result<Layered> {
    load_layers_with(home, root, session, builtin_registry())
}

/// Loads every layer against `registry`; a project with anything to approve is trust-filtered.
pub fn load_layers_with(
    home: &TeffHome,
    root: &Path,
    session: &[(String, String)],
    registry: &Registry,
) -> Result<Layered> {
    let unapproved = trust::trust_hash(root).is_some();
    Ok(resolve(home, root, session, registry, unapproved)?.layered)
}

/// [`load_layers_with`] for a project whose trusted surface is approved: nothing is filtered.
pub fn load_layers_trusted(
    home: &TeffHome,
    root: &Path,
    session: &[(String, String)],
    registry: &Registry,
) -> Result<Layered> {
    Ok(resolve(home, root, session, registry, false)?.layered)
}

/// The layer, the preset name with its position, and the file of one workflow layer.
type NamedPreset = (LayerKind, Option<(String, Span)>, PathBuf);

/// What [`resolve`] hands the loader: the merged typed inputs, sources and the layered view.
pub(crate) struct Resolved {
    pub config: Value,
    /// v2 names; [`workflow::to_typed`] turns it into the typed view.
    pub workflow: Value,
    pub sources: BTreeMap<String, String>,
    pub layered: Layered,
}

impl Resolved {
    /// The origin of every key, for `teff config --origin`.
    pub fn origins(&self) -> BTreeMap<String, Origin> {
        self.layered.origins.clone()
    }
}

/// Reads every file and applies the layers and the lock rule; `filter_project` drops the trusted surface.
pub(crate) fn resolve(
    home: &TeffHome,
    root: &Path,
    session: &[(String, String)],
    registry: &Registry,
    filter_project: bool,
) -> Result<Resolved> {
    let project_dir = normalise_path(&root.join(".teff"));
    let builtin_cfg = to_json(&Config::default());
    let mut builtin_wf = to_json(&Workflow::default());
    workflow::to_v2(&mut builtin_wf);
    let mut warnings = Vec::new();
    let mut notes = Vec::new();

    let mut cfg_layers: Vec<MergeLayer> = Vec::new();
    for (kind, path) in [
        (LayerKind::Global, normalise_path(&home.config_toml())),
        (LayerKind::Project, normalise_path(&project_dir.join("config.toml"))),
    ] {
        let Some(text) = read_optional(&path)? else { continue };
        let parsed = config::parse(&path, &text)?;
        warnings.extend(parsed.warnings(&path));
        let mut value = parsed.value;
        if kind == LayerKind::Project && filter_project {
            merge::remove_keys(&mut value, &trust::CONFIG_SURFACE);
            trust::filter_registry(&mut value, registry, "");
        }
        let mut layer = MergeLayer::new(kind, path, value);
        layer.spans = spans_of(&text);
        cfg_layers.push(layer);
    }

    let mut wf_layers: Vec<MergeLayer> = Vec::new();
    let mut presets: Vec<NamedPreset> = Vec::new();
    let mut global_lock: Option<(PathBuf, Vec<String>, Span)> = None;
    for (kind, dir) in [(LayerKind::Global, normalise_path(home.root())), (LayerKind::Project, project_dir.clone())] {
        let (path, format) = workflow_path(&dir);
        let Some(text) = read_optional(&path)? else { continue };
        let mut file = match format {
            Format::Toml => workflow::parse_toml(&path, &text, registry)?,
            Format::Json => {
                let mut parsed = workflow::parse(&path, &text)?;
                warnings.extend(parsed.warnings(&path));
                notes.push(legacy_note(&path, &parsed.value, kind == LayerKind::Global));
                if kind == LayerKind::Project && filter_project {
                    merge::remove_keys(&mut parsed.value, &trust::WORKFLOW_SURFACE);
                    trust::filter_registry(&mut parsed.value, registry, "workflow.");
                }
                LayerFile::from_json(parsed)
            }
        };
        if format == Format::Toml {
            warnings.extend(file.warnings(&path));
            if kind == LayerKind::Project && filter_project {
                trust::filter_workflow_v2(&mut file.value, registry);
            }
        }
        presets.push((kind, file.preset.clone(), path.clone()));
        if !file.lock.is_empty() {
            if kind == LayerKind::Global {
                global_lock = Some((path.clone(), file.lock.clone(), file.lock_at));
            } else {
                warnings.push(format!(
                    "policy.lock in {} is ignored; only the global workflow file locks keys",
                    path.display()
                ));
            }
        }
        let mut layer = MergeLayer::new(kind, path, file.value);
        layer.spans = file.spans;
        if !(kind == LayerKind::Project && filter_project) {
            layer.directives = file.directives;
        }
        wf_layers.push(layer);
    }

    let (session_cfg, session_wf, session_preset) = session_values(session, registry)?;
    if get_path(&session_wf, "policy.lock").is_some() {
        warnings.push("policy.lock set with --set is ignored; only the global workflow file locks keys".into());
    }

    let preset = match session_preset {
        Some(name) => Some((name, None, LayerKind::Session)),
        None => presets
            .iter()
            .rev()
            .find_map(|(kind, p, path)| p.clone().map(|(n, at)| (n, Some((path.clone(), at)), *kind))),
    };
    let floor_preset = preset.as_ref().is_some_and(|(_, _, kind)| *kind == LayerKind::Global);
    if let Some((name, from, named_by)) = &preset {
        let mut files = match workflow_file::chain(name, home.root(), root) {
            Ok(files) => files,
            Err(problems) => {
                let (file, line, msg) = match problems.iter().find(|p| p.key != "(name)") {
                    Some(first) => {
                        let rest = problems.iter().filter(|p| *p != first).map(|p| format!("\n{p}"));
                        let msg = format!("{}: found {}; accepted {}", first.key, first.found, first.accepted);
                        (Some(first.file.clone()), first.line as u32, rest.fold(msg, |all, p| all + &p))
                    }
                    None => {
                        let known = workflow_file::names(home.root(), root).join(", ");
                        (None, 0, format!("unknown preset `{name}`; known presets: {known}"))
                    }
                };
                return Err(match (file, from) {
                    (Some(file), _) => ConfigError::At { file, line, col: 1, msg },
                    (None, Some((file, at))) => ConfigError::At { file: file.clone(), line: at.line, col: at.col, msg },
                    (None, None) => ConfigError::Invalid { path: PathBuf::from("--set"), message: msg },
                });
            }
        };
        // A user's own `none.toml` is not the shipped alias, so it gets no note.
        if files.last().is_some_and(|f| f.origin == FileOrigin::Shipped) {
            notes.extend(presets::legacy_note(name).map(str::to_string));
        }
        if filter_project {
            let global = wf_layers.iter().find(|l| l.kind == LayerKind::Global).map(|l| &l.value);
            trust::filter_weakening(&mut files, global, (&builtin_cfg, &builtin_wf), registry, &mut warnings);
        }
        let shipped = workflow_file::merged(&files);
        let from_project = files.iter().any(|f| f.origin == FileOrigin::Project);
        let (mut pc, mut pw) = preset_tables(&shipped)?;
        if (*named_by == LayerKind::Project || from_project) && filter_project {
            trust::filter_preset(&mut pc, &mut pw, registry);
        }
        let file = files.last().map_or_else(|| PathBuf::from(format!("presets/{name}.toml")), |f| f.path.clone());
        for (value, layers) in [(pc, &mut cfg_layers), (pw, &mut wf_layers)] {
            if value.as_object().is_some_and(|m| !m.is_empty()) {
                let mut layer = MergeLayer::new(LayerKind::Preset, file.clone(), value);
                layer.label = Some(format!("preset {name}"));
                layers.insert(0, layer);
            }
        }
    }
    for (value, layers) in [(session_cfg, &mut cfg_layers), (session_wf, &mut wf_layers)] {
        if value.as_object().is_some_and(|m| !m.is_empty()) {
            let mut layer = MergeLayer::new(LayerKind::Session, PathBuf::from("--set"), value);
            layer.label = Some("session".into());
            layers.push(layer);
        }
    }

    let mc = merge::merge(&cfg_layers, &config::CONCAT, "", &builtin_cfg);
    let mw = merge::merge(&wf_layers, &workflow::CONCAT, "workflow", &builtin_wf);
    warnings.extend(mc.warnings.iter().cloned());
    warnings.extend(mw.warnings.iter().cloned());
    if let Some((file, keys, at)) = &global_lock {
        let cx = LockCx {
            registry,
            builtin_cfg: &builtin_cfg,
            builtin_wf: &builtin_wf,
            cfg: (&cfg_layers, &mc),
            wf: (&wf_layers, &mw),
            declared: (file.as_path(), *at),
            floor_preset,
        };
        warnings.extend(check_locks(&cx, keys)?);
    }

    let layered = build_layered(&cfg_layers, &wf_layers, &mc, &mw, &builtin_cfg, &builtin_wf, warnings, notes);
    let mut sources = mc.sources;
    sources.extend(mw.sources);
    alias_typed(&mut sources);
    Ok(Resolved { config: mc.value, workflow: mw.value, sources, layered })
}

fn legacy_note(path: &Path, typed: &Value, global: bool) -> String {
    let flag = if global { " --global" } else { "" };
    let mut note = format!(
        "{} is a version 1 workflow file; `teff config migrate{flag}` converts it to workflow.toml",
        path.display()
    );
    if typed.get("output_style").is_some() {
        note.push_str(" (output_style is dropped there; nothing reads it)");
    }
    note
}

fn spans_of(text: &str) -> BTreeMap<String, Span> {
    toml_edit::Document::parse(text)
        .map(|doc| workflow::collect_spans(&doc, text))
        .unwrap_or_default()
}

/// A shipped preset's `config.toml` keys and workflow keys, as JSON objects (workflow in v2 names).
pub(crate) fn preset_tables(preset: &presets::Preset) -> Result<(Value, Value)> {
    let bad = |message: String| ConfigError::Invalid { path: PathBuf::from(format!("presets/{}.toml", preset.name)), message };
    let cfg = serde_json::to_value(&preset.config).map_err(|e| bad(e.to_string()))?;
    let mut wf = serde_json::to_value(&preset.workflow).map_err(|e| bad(e.to_string()))?;
    workflow::to_v2(&mut wf);
    Ok((cfg, wf))
}

/// What a preset's `config.toml` and workflow tables amount to over the built-in defaults.
pub(crate) fn preset_effect(cfg: &Value, wf: &Value) -> (Value, Value) {
    fn overlay(base: &mut Value, over: &Value) {
        match (base, over) {
            (Value::Object(b), Value::Object(o)) => o.iter().for_each(|(k, v)| overlay(b.entry(k.clone()).or_insert(Value::Null), v)),
            (b, o) => *b = o.clone(),
        }
    }
    let mut builtin_cfg = to_json(&Config::default());
    let mut builtin_wf = to_json(&Workflow::default());
    workflow::to_v2(&mut builtin_wf);
    overlay(&mut builtin_cfg, cfg);
    overlay(&mut builtin_wf, wf);
    (builtin_cfg, builtin_wf)
}

/// Registers the typed names (`workflow.roles.<r>`) of v2-named keys next to them.
fn alias_typed<V: Clone>(map: &mut BTreeMap<String, V>) {
    let extra: Vec<(String, V)> = map
        .iter()
        .filter_map(|(k, v)| {
            let rel = k.strip_prefix("workflow.")?;
            Some((format!("workflow.{}", workflow::typed_key(rel)?), v.clone()))
        })
        .collect();
    map.extend(extra);
}

/// The v2 spelling of a key: `workflow.roles.<r>` is `workflow.agents.<r>.models`.
fn canonical_key(key: &str) -> String {
    match key.strip_prefix("workflow.") {
        Some(rel) => format!("workflow.{}", workflow::v2_key(rel).unwrap_or_else(|| rel.to_string())),
        None => key.to_string(),
    }
}

fn lookup<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let (first, rest) = match key.split_once('.') {
        Some((f, r)) => (f, Some(r)),
        None => (key, None),
    };
    let top = table.get(first)?;
    match rest {
        None => Some(top),
        Some(rest) => rest.split('.').try_fold(top, |cur, seg| cur.get(seg)),
    }
}

/// The origin of a key: its own entry, else the nearest ancestor's.
pub(crate) fn nearest<'a>(origins: &'a BTreeMap<String, Origin>, key: &str) -> Option<&'a Origin> {
    let mut k = key;
    loop {
        if let Some(o) = origins.get(k) {
            return Some(o);
        }
        k = &k[..k.rfind('.')?];
    }
}

pub(crate) fn json_to_toml(v: &Value) -> Option<toml::Value> {
    Some(match v {
        Value::Null => return None,
        Value::Bool(b) => toml::Value::Boolean(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => toml::Value::Integer(i),
            None => toml::Value::Float(n.as_f64()?),
        },
        Value::String(s) => toml::Value::String(s.clone()),
        Value::Array(a) => toml::Value::Array(a.iter().filter_map(json_to_toml).collect()),
        Value::Object(m) => toml::Value::Table(json_table(m)),
    })
}

fn json_table(m: &serde_json::Map<String, Value>) -> toml::Table {
    m.iter()
        .filter_map(|(k, v)| Some((k.clone(), json_to_toml(v)?)))
        .collect()
}

/// A config object and a workflow object as one table, the workflow under `workflow`.
fn unified(cfg: &Value, wf: &Value) -> toml::Table {
    let mut table = cfg.as_object().map(json_table).unwrap_or_default();
    table.insert(
        "workflow".into(),
        toml::Value::Table(wf.as_object().map(json_table).unwrap_or_default()),
    );
    table
}

#[allow(clippy::too_many_arguments)]
fn build_layered(
    cfg_layers: &[MergeLayer],
    wf_layers: &[MergeLayer],
    mc: &Merged,
    mw: &Merged,
    builtin_cfg: &Value,
    builtin_wf: &Value,
    warnings: Vec<String>,
    notes: Vec<String>,
) -> Layered {
    let empty = Value::Object(Default::default());
    let mut layers = vec![Layer {
        kind: LayerKind::Builtin,
        file: None,
        table: unified(builtin_cfg, builtin_wf),
        spans: BTreeMap::new(),
    }];
    let shown = |l: &MergeLayer| matches!(l.kind, LayerKind::Preset | LayerKind::Global | LayerKind::Project).then(|| normalise_path(&l.path));
    for (is_wf, list) in [(false, cfg_layers), (true, wf_layers)] {
        for l in list {
            let (table, spans) = if is_wf {
                let spans = l.spans.iter().map(|(k, s)| (format!("workflow.{k}"), *s)).collect();
                (unified(&empty, &l.value), spans)
            } else {
                (unified(&l.value, &empty), l.spans.clone())
            };
            layers.push(Layer { kind: l.kind, file: shown(l), table, spans });
        }
    }
    layers.sort_by_key(|l| l.kind);
    let mut origins = mc.origins.clone();
    origins.extend(mw.origins.clone());
    alias_typed(&mut origins);
    Layered {
        layers,
        warnings,
        notes,
        merged: unified(&mc.value, &mw.value),
        builtin: unified(builtin_cfg, builtin_wf),
        origins,
        builtin_origin: Origin::default(),
    }
}

/// `--set` pairs as config keys, workflow keys (v2 names) and the preset; a bad key or value is the error.
fn session_values(session: &[(String, String)], registry: &Registry) -> Result<(Value, Value, Option<String>)> {
    let mut cfg = Value::Object(Default::default());
    let mut wf = Value::Object(Default::default());
    let mut preset = None;
    for (key, raw) in session {
        let (is_wf, rel) = match key.strip_prefix("workflow.") {
            Some(rel) => (true, rel),
            None => {
                let first = key.split('.').next().unwrap_or("");
                (workflow::CORE_KEYS.contains(&first), key.as_str())
            }
        };
        if is_wf && rel.split('.').next() == Some("merge") {
            return Err(ConfigError::Invalid {
                path: PathBuf::from("--set"),
                message: "merge directives are written in a workflow file, not set with --set".into(),
            });
        }
        let value = session_pair(key, rel, raw, is_wf, registry)?;
        if is_wf && rel == "preset" {
            preset = value.as_str().map(str::to_string);
        }
        if is_wf {
            let rel = workflow::v2_key(rel).unwrap_or_else(|| rel.to_string());
            merge::set_path(&mut wf, &rel, value);
        } else {
            merge::set_path(&mut cfg, rel, value);
        }
    }
    Ok((cfg, wf, preset))
}

/// The value of one `--set` pair: read as a TOML value when the key accepts that, else as text.
fn session_pair(key: &str, rel: &str, raw: &str, is_wf: bool, registry: &Registry) -> Result<Value> {
    let as_toml = toml::from_str::<toml::Table>(&format!("v = {raw}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .and_then(|v| serde_json::to_value(v).ok());
    let mut candidates: Vec<Value> = as_toml.into_iter().collect();
    candidates.push(Value::String(raw.to_string()));
    let typed = workflow::typed_key(rel).unwrap_or_else(|| rel.to_string());
    if is_wf && rules::rule(&format!("workflow.{typed}")).is_some_and(|r| r.kind == ValueKind::ModelList) {
        // A TOML value is read only as TOML: `["a/b", "bad"]` must not become one model.
        if candidates.len() > 1 {
            candidates.truncate(1);
        }
        for c in &mut candidates {
            if c.is_string() {
                *c = Value::Array(vec![c.take()]);
            }
        }
    }
    let mut first = None;
    for candidate in candidates {
        match check_pair(key, rel, &candidate, is_wf, registry) {
            Ok(()) => return Ok(candidate),
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    Err(first.expect("at least one candidate"))
}

/// Validates one `--set` value by loading it as a one-key file of its kind.
fn check_pair(key: &str, rel: &str, value: &Value, is_wf: bool, registry: &Registry) -> Result<()> {
    let session = PathBuf::from("--set");
    let invalid = |message: String| ConfigError::Invalid { path: session.clone(), message };
    let mut doc = Value::Object(Default::default());
    merge::set_path(&mut doc, rel, value.clone());
    let table = json_to_toml(&doc).ok_or_else(|| invalid(format!("{key} has no value")))?;
    let text = toml::to_string(&table).map_err(|e| invalid(e.to_string()))?;
    let (unknown, refused) = if is_wf {
        let file = workflow::parse_toml(&session, &text, registry)?;
        (file.parsed.unknown.clone(), file.parsed.refused.clone())
    } else {
        let parsed = config::parse(&session, &text)?;
        if parsed.yolo {
            return Err(invalid("yolo is set per project with /mode, never in a file or with --set".into()));
        }
        (parsed.unknown.clone(), parsed.refused.clone())
    };
    if !unknown.is_empty() {
        return Err(super::edit::unknown_key(key));
    }
    match refused.first() {
        Some((_, message)) => Err(invalid(message.clone())),
        None => Ok(()),
    }
}

/// The registry row of `key` (`*` is one segment), found under either spelling of a workflow key.
pub(crate) fn registry_find<'a>(registry: &'a Registry, key: &str) -> Option<&'a Key> {
    let alt = key
        .strip_prefix("workflow.")
        .and_then(|rel| workflow::typed_key(rel).or_else(|| workflow::v2_key(rel)))
        .map(|rel| format!("workflow.{rel}"));
    registry
        .all()
        .iter()
        .find(|k| covers(k.path, key, true) || alt.as_deref().is_some_and(|a| covers(k.path, a, true)))
}

/// Whether the registry has a row at, above or below `key`.
pub(crate) fn registry_knows(registry: &Registry, key: &str) -> bool {
    registry.all().iter().any(|k| covers(k.path, key, false))
}

/// Segment-wise match with `*` as a wildcard; unless `exact`, one side may be a prefix of the other.
fn covers(pattern: &str, key: &str, exact: bool) -> bool {
    let (mut p, mut k) = (pattern.split('.'), key.split('.'));
    loop {
        match (p.next(), k.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a == "*" || a == b => {}
            (None, Some(_)) | (Some(_), None) => return !exact,
            _ => return false,
        }
    }
}

struct LockCx<'a> {
    registry: &'a Registry,
    builtin_cfg: &'a Value,
    builtin_wf: &'a Value,
    cfg: (&'a [MergeLayer], &'a Merged),
    wf: (&'a [MergeLayer], &'a Merged),
    /// The global file that locks and the position of its `lock` list.
    declared: (&'a Path, Span),
    /// Whether the lock floor holds the preset layer: only a preset the global file named.
    floor_preset: bool,
}

/// The layers up to and including `max` (the lists are in layer order).
fn upto(layers: &[MergeLayer], max: LayerKind) -> &[MergeLayer] {
    &layers[..layers.iter().take_while(|l| l.kind <= max).count()]
}

/// The lock floor: the global layer, and the preset layer only when the global file named the preset.
fn floor_layers(layers: &[MergeLayer], preset: bool) -> &[MergeLayer] {
    let global = upto(layers, LayerKind::Global);
    let skip = if preset { 0 } else { global.iter().take_while(|l| l.kind == LayerKind::Preset).count() };
    &global[skip..]
}

/// The unified keys a `[policy].lock` entry names: the workflow key, the `config.toml` key, or both when a name lives in both files.
fn lock_keys(entry: &str, cx: &LockCx<'_>) -> Vec<String> {
    if let Some(rel) = entry.strip_prefix("workflow.") {
        return vec![format!("workflow.{}", workflow::v2_key(rel).unwrap_or_else(|| rel.to_string()))];
    }
    let wf_key = format!("workflow.{}", workflow::v2_key(entry).unwrap_or_else(|| entry.to_string()));
    let mut keys = Vec::new();
    if registry_find(cx.registry, &wf_key).is_some() || get_path(cx.builtin_wf, entry).is_some() {
        keys.push(wf_key.clone());
    }
    if registry_find(cx.registry, entry).is_some() || get_path(cx.builtin_cfg, entry).is_some() {
        keys.push(entry.to_string());
    }
    if keys.is_empty() {
        keys.push(wf_key);
    }
    keys
}

/// The value at a dotted path; a numeric segment indexes an array.
fn value_at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |cur, seg| match cur {
        Value::Array(items) => items.get(seg.parse::<usize>().ok()?),
        other => other.as_object()?.get(seg),
    })
}

/// Every concrete path `segs` names in `v`: `*` is any table key and an array of tables is every element.
fn expand(v: &Value, segs: &[&str], at: &mut Vec<String>, fanned: bool, in_array: bool, out: &mut BTreeMap<String, bool>) {
    let Some((first, rest)) = segs.split_first() else {
        *out.entry(at.join(".")).or_insert(false) |= in_array;
        return;
    };
    match v {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                at.push(i.to_string());
                expand(item, segs, at, true, true, out);
                at.pop();
            }
        }
        Value::Object(m) if *first == "*" => {
            for (k, child) in m {
                at.push(k.clone());
                expand(child, rest, at, true, in_array, out);
                at.pop();
            }
        }
        Value::Object(m) => {
            at.push((*first).to_string());
            match m.get(*first) {
                Some(child) => expand(child, rest, at, fanned, in_array, out),
                // An entry that leaves the locked field unset still has its default.
                None if fanned && rest.is_empty() => expand(&Value::Null, rest, at, fanned, in_array, out),
                None => {}
            }
            at.pop();
        }
        _ => {}
    }
}

/// The value no other value in `vals` is stricter than, for a lock over an array of tables.
fn strictest(strict: Strict, vals: Vec<Value>) -> Option<Value> {
    vals.into_iter().reduce(|acc, v| if looser(strict, &v, &acc) == Ok(true) { v } else { acc })
}

/// One file's view of a locked key.
struct Side<'a> {
    rel: String,
    prefix: &'static str,
    def: &'a Key,
    builtin: &'a Value,
    layers: &'a [MergeLayer],
    floor: &'a Merged,
    project: &'a Merged,
    full: &'a Merged,
}

impl Side<'_> {
    fn ukey(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }

    fn value_in(&self, m: &Merged, path: &str) -> Option<Value> {
        value_at(&m.value, path).or_else(|| value_at(self.builtin, path)).cloned()
    }

    fn default(&self) -> Option<Value> {
        self.def.default.as_ref().and_then(|d| serde_json::to_value(d).ok())
    }

    fn explicit(&self, m: &Merged, path: &str) -> bool {
        merge::source_of(&m.sources, &self.ukey(path)).is_some()
    }

    fn fans_out(&self) -> bool {
        self.rel.contains('*')
    }

    /// The concrete paths the key names in any stage, each with whether it passes through an array of tables.
    fn paths(&self) -> Vec<(String, bool)> {
        let segs: Vec<&str> = self.rel.split('.').collect();
        let mut out = BTreeMap::new();
        for tree in [&self.floor.value, &self.project.value, &self.full.value, self.builtin] {
            expand(tree, &segs, &mut Vec::new(), false, false, &mut out);
        }
        if out.is_empty() && !self.fans_out() {
            out.insert(self.rel.clone(), false);
        }
        out.into_iter().collect()
    }

    /// The locked value at `path`: the floor's, else the built-in one, else the default of an entry the floor lacks.
    fn locked(&self, path: &str, in_array: bool) -> Option<Value> {
        if in_array {
            let segs: Vec<&str> = self.rel.split('.').collect();
            let mut found = BTreeMap::new();
            expand(&self.floor.value, &segs, &mut Vec::new(), false, false, &mut found);
            let vals = found.keys().filter_map(|p| value_at(&self.floor.value, p).cloned()).collect();
            return strictest(self.def.strict, vals).or_else(|| self.default());
        }
        self.value_in(self.floor, path)
            .or_else(|| if self.fans_out() { self.default() } else { None })
    }
}

// [SOT:cfg:lock] Locked keys: a project or session value may only tighten the global value.
fn check_locks(cx: &LockCx<'_>, entries: &[String]) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let (cfg_layers, cfg_full) = cx.cfg;
    let (wf_layers, wf_full) = cx.wf;
    let stages = |layers: &[MergeLayer], concat: &[&str], prefix: &str, base: &Value| {
        [floor_layers(layers, cx.floor_preset), upto(layers, LayerKind::Project)].map(|l| merge::merge(l, concat, prefix, base))
    };
    let [cfg_floor, cfg_project] = stages(cfg_layers, &config::CONCAT, "", cx.builtin_cfg);
    let [wf_floor, wf_project] = stages(wf_layers, &workflow::CONCAT, "workflow", cx.builtin_wf);
    for entry in entries {
        let mut sides = Vec::new();
        for key in lock_keys(entry, cx) {
            // A text key is not lockable; a list of text values locks as a subset or superset.
            let def = registry_find(cx.registry, &key).filter(|d| {
                matches!(d.strict, Strict::Subset | Strict::Superset)
                    || (d.strict != Strict::None && !matches!(d.kind.0, ValueKind::Text))
            });
            let Some(def) = def else { continue };
            sides.push(match key.strip_prefix("workflow.") {
                Some(rel) => Side { rel: rel.to_string(), prefix: "workflow.", def, builtin: cx.builtin_wf, layers: wf_layers, floor: &wf_floor, project: &wf_project, full: wf_full },
                None => Side { rel: key.clone(), prefix: "", def, builtin: cx.builtin_cfg, layers: cfg_layers, floor: &cfg_floor, project: &cfg_project, full: cfg_full },
            });
        }
        if sides.is_empty() {
            warnings.push(format!("policy.lock names {entry}, which cannot be locked; the lock is ignored"));
            continue;
        }
        // A name in both files: the file the sync reads wins at the floor, and each file's own value is checked.
        let dual = sides.len() > 1;
        let paths: Vec<Vec<(String, bool)>> = sides.iter().map(Side::paths).collect();
        let single = |i: usize| (paths[i].len() == 1 && !paths[i][0].1 && !sides[i].fans_out()).then(|| paths[i][0].0.clone());
        let shared = match dual.then(|| (single(0), single(1))) {
            Some((Some(wf_path), Some(cfg_path))) => {
                let (wf, cfg) = (&sides[0], &sides[1]);
                if wf.explicit(wf.floor, &wf_path) { wf.locked(&wf_path, false) } else { cfg.locked(&cfg_path, false) }
            }
            _ => None,
        };
        let mut locked_any = false;
        for (side, list) in sides.iter().zip(&paths) {
            for (path, in_array) in list {
                let Some(locked) = shared.clone().or_else(|| side.locked(path, *in_array)) else { continue };
                locked_any = true;
                for (kind, stage) in [(LayerKind::Project, side.project), (LayerKind::Session, side.full)] {
                    if shared.is_some() && !side.explicit(stage, path) && !side.explicit(side.floor, path) {
                        continue;
                    }
                    let fanned = side.fans_out() || *in_array;
                    let Some(now) = side.value_in(stage, path).or_else(|| if fanned { side.default() } else { None }) else { continue };
                    let verdict = looser(side.def.strict, &locked, &now);
                    if !matches!(verdict, Ok(false)) {
                        let detail = match verdict {
                            Err(why) => why,
                            _ => format!("is looser than {locked}"),
                        };
                        let key = side.ukey(path);
                        // A value that fell back to its default has no origin: name the layer that dropped it.
                        let origin = nearest(&stage.origins, &key).cloned().unwrap_or_else(|| {
                            let layer = upto(side.layers, kind).last();
                            Origin {
                                layer: kind,
                                file: layer.filter(|l| l.kind != LayerKind::Session).map(|l| l.path.clone()),
                                line: None,
                                col: None,
                            }
                        });
                        let (file, line, col) = (
                            origin.file.unwrap_or_else(|| PathBuf::from("--set")),
                            origin.line.unwrap_or(1),
                            origin.col.unwrap_or(1),
                        );
                        let (decl_file, decl) = cx.declared;
                        return Err(ConfigError::At {
                            file,
                            line,
                            col,
                            msg: format!(
                                "{key} = {now} {detail}; the global value is locked in {}:{}:{}",
                                decl_file.display(),
                                decl.line,
                                decl.col
                            ),
                        });
                    }
                }
            }
        }
        if !locked_any {
            warnings.push(format!("policy.lock names {entry}, which matches no entry with a value; the lock has no effect"));
        }
    }
    Ok(warnings)
}

/// Whether `now` is looser than `locked`; an error when they cannot be compared (a wrong type is refused).
pub(crate) fn looser(strict: Strict, locked: &Value, now: &Value) -> std::result::Result<bool, String> {
    let as_enforce = |v: &Value| match v.as_str()? {
        "off" => Some(Enforce::Off),
        "warn" => Some(Enforce::Warn),
        "block" => Some(Enforce::Block),
        _ => None,
    };
    let as_number = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(rules::duration_ms).map(|n| n as f64));
    let cannot = |what: &str| Err(format!("is not {what}, so it cannot be compared with the locked value {locked}"));
    match strict {
        Strict::None => Ok(false),
        Strict::Enforce => match (as_enforce(locked), as_enforce(now)) {
            (Some(g), Some(v)) => Ok(v < g),
            _ => cannot("off, warn or block"),
        },
        Strict::Lower | Strict::Higher => match (as_number(locked), as_number(now)) {
            (Some(g), Some(v)) => Ok(if strict == Strict::Lower { v > g } else { v < g }),
            _ => cannot("a number"),
        },
        Strict::Bool(strict_value) => match (locked.as_bool(), now.as_bool()) {
            (Some(g), Some(v)) => Ok(g == strict_value && v != strict_value),
            _ => cannot("true or false"),
        },
        Strict::Subset => match (locked.as_array(), now.as_array()) {
            (Some(g), Some(v)) => Ok(!v.iter().all(|x| g.contains(x))),
            _ => cannot("a list"),
        },
        Strict::Superset => match (locked.as_array(), now.as_array()) {
            (Some(g), Some(v)) => Ok(!g.iter().all(|x| v.contains(x))),
            _ => cannot("a list"),
        },
        Strict::Order(order) => match (locked.as_str().and_then(|v| strict.rank(v)), now.as_str().and_then(|v| strict.rank(v))) {
            (Some(g), Some(v)) => Ok(v < g),
            _ => cannot(&format!("one of {}", order.join(", ").replace('|', " or "))),
        },
    }
}
