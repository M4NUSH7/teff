//! Key registry: every config and workflow key with its kind, default, lock and enforcement rules.

pub mod keys;
pub mod stops;
mod table;
mod tiers;
// config/mod.rs belongs to 20/01, so the presets module hangs off the registry it validates against.
#[path = "../presets/mod.rs"]
pub mod presets;

use std::sync::LazyLock;

pub use tiers::apply_tiers;

use super::rules::ValueKind;

/// The file a key lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFile {
    Config,
    Workflow,
}

impl ConfigFile {
    /// The file name as shown to the user.
    pub fn name(self) -> &'static str {
        match self {
            Self::Config => "config.toml",
            Self::Workflow => "workflow.toml",
        }
    }
}

/// The value kind of a key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyKind(pub ValueKind);

/// An enforcement level, ordered from weakest to strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Enforce {
    Off,
    Warn,
    Block,
}

impl Enforce {
    pub fn parse(text: &str) -> Option<Enforce> {
        match text {
            "off" => Some(Self::Off),
            "warn" => Some(Self::Warn),
            "block" => Some(Self::Block),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Block => "block",
        }
    }
}

/// The direction a locked key may still move in a higher layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strict {
    None,
    Enforce,
    Lower,
    Higher,
    Bool(bool),
    Subset,
    /// A higher layer may add list entries, never drop one (ask lists, bug 28 F3).
    Superset,
    /// Allowed values from loosest to strictest; an entry may join equal-rank alternatives with `|`.
    Order(&'static [&'static str]),
}

impl Strict {
    /// A short label for the schema table.
    pub fn label(self) -> String {
        match self {
            Self::None => "",
            Self::Enforce => "off<warn<block",
            Self::Lower => "lower",
            Self::Higher => "higher",
            Self::Bool(true) => "true",
            Self::Bool(false) => "false",
            Self::Subset => "subset",
            Self::Superset => "superset",
            Self::Order(order) => return order.join("<"),
        }
        .to_string()
    }

    /// The rank of `value` in an `Order` list (0 is loosest); `None` for any other kind or an unlisted value.
    pub fn rank(self, value: &str) -> Option<usize> {
        let Self::Order(order) = self else { return None };
        order.iter().position(|entry| entry.split('|').any(|alt| alt == value))
    }
}

/// One registered key.
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    /// Dotted path; a key of `workflow.toml` carries the `workflow.` prefix, as in `rules`; `*` is one segment.
    pub path: &'static str,
    pub file: ConfigFile,
    pub kind: KeyKind,
    pub default: Option<toml::Value>,
    /// A note for the range column when the kind's own bound is not the whole story (`glob[]`).
    pub range: Option<&'static str>,
    pub template: bool,
    pub lockable: bool,
    pub enforce: bool,
    pub strict: Strict,
    pub trust: bool,
    /// Left out of `/config` and bare `teff config`; `teff config schema` still lists it.
    pub hidden: bool,
    pub doc: &'static str,
    /// Who sees the key first; `None` until the data file or the row sets it.
    pub tier: Option<Tier>,
    pub help: String,
    pub why: String,
    pub example: String,
    /// The positions of a slider over the key (the text `config::set` accepts); empty for none.
    pub stops: Vec<String>,
}

/// How prominent a key is in the settings views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Everyday,
    Advanced,
    File,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Everyday => "everyday",
            Self::Advanced => "advanced",
            Self::File => "file",
        }
    }

    pub fn parse(word: &str) -> Option<Tier> {
        match word {
            "everyday" => Some(Self::Everyday),
            "advanced" => Some(Self::Advanced),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// One absent field of one key, as `Registry::missing` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub path: String,
    pub field: &'static str,
}

impl Key {
    pub fn new(path: &'static str, file: ConfigFile, kind: ValueKind, doc: &'static str) -> Key {
        Key {
            path,
            file,
            kind: KeyKind(kind),
            default: None,
            range: None,
            template: false,
            lockable: false,
            enforce: false,
            strict: Strict::None,
            trust: false,
            hidden: false,
            doc,
            tier: None,
            help: String::new(),
            why: String::new(),
            example: String::new(),
            stops: Vec::new(),
        }
    }

    /// Sets the tier, help, why and example of the row.
    pub fn about(mut self, tier: Tier, help: &str, why: &str, example: &str) -> Key {
        self.tier = Some(tier);
        self.help = help.to_string();
        self.why = why.to_string();
        self.example = example.to_string();
        self
    }

    /// A `config.toml` key.
    pub fn config(path: &'static str, kind: ValueKind, doc: &'static str) -> Key {
        Key::new(path, ConfigFile::Config, kind, doc)
    }

    /// A `workflow.toml` key; `path` carries the `workflow.` prefix.
    pub fn workflow(path: &'static str, kind: ValueKind, doc: &'static str) -> Key {
        Key::new(path, ConfigFile::Workflow, kind, doc)
    }

    pub fn d_int(mut self, v: i64) -> Key {
        self.default = Some(toml::Value::Integer(v));
        self
    }

    pub fn d_float(mut self, v: f64) -> Key {
        self.default = Some(toml::Value::Float(v));
        self
    }

    pub fn d_bool(mut self, v: bool) -> Key {
        self.default = Some(toml::Value::Boolean(v));
        self
    }

    pub fn d_text(mut self, v: &str) -> Key {
        self.default = Some(toml::Value::String(v.to_string()));
        self
    }

    pub fn d_list(mut self, v: &[&str]) -> Key {
        self.default = Some(strs(v));
        self
    }

    pub fn with_range(mut self, note: &'static str) -> Key {
        self.range = Some(note);
        self
    }

    /// The value is a template (`${...}`, section 5 of the plan).
    pub fn as_template(mut self) -> Key {
        self.template = true;
        self
    }

    /// The key may be locked; `strict` says which way a higher layer may still move it.
    pub fn locked(mut self, strict: Strict) -> Key {
        self.strict = strict;
        self.lockable = strict != Strict::None;
        self
    }

    /// An `off | warn | block` key: lockable, stricter is higher.
    pub fn enforced(mut self) -> Key {
        self.enforce = true;
        self.locked(Strict::Enforce)
    }

    /// The key is in the trust surface: a project layer is filtered until approved.
    pub fn trusted(mut self) -> Key {
        self.trust = true;
        self
    }

    /// The key is left out of `/config` and bare `teff config`.
    pub fn hidden(mut self) -> Key {
        self.hidden = true;
        self
    }

    /// The path inside its own file: the `workflow.` prefix removed for `workflow.toml` keys.
    pub fn file_path(&self) -> &'static str {
        match self.file {
            ConfigFile::Workflow => self.path.strip_prefix("workflow.").unwrap_or(self.path),
            ConfigFile::Config => self.path,
        }
    }

    /// The range column: the explicit note, else the kind's bound.
    pub fn range_text(&self) -> Option<String> {
        self.range.map(String::from).or_else(|| self.kind.0.label())
    }

    /// The default as TOML text, empty when the key has none.
    pub fn default_text(&self) -> String {
        self.default.as_ref().map(|v| v.to_string()).unwrap_or_default()
    }
}

/// A TOML array of strings.
pub fn strs(items: &[&str]) -> toml::Value {
    toml::Value::Array(items.iter().map(|s| toml::Value::String((*s).to_string())).collect())
}

/// Whether the dotted `pattern` (`*` is one segment) matches `key`.
pub fn path_matches(pattern: &str, key: &str) -> bool {
    let (mut p, mut k) = (pattern.split('.'), key.split('.'));
    loop {
        match (p.next(), k.next()) {
            (None, None) => return true,
            (Some(ps), Some(ks)) if ps == "*" || ps == ks => {}
            _ => return false,
        }
    }
}

static BUILTIN: LazyLock<Registry> = LazyLock::new(|| Registry::from_keys(stops::apply_stops(apply_tiers(keys::all_rows(), include_str!("tiers.toml")).expect("tiers.toml is valid"))));

/// Every key teff knows.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    keys: Vec<Key>,
}

impl Registry {
    // [SOT:cfg:schema] The key registry (S3); later units add rows in `schema/keys/<area>.rs`.
    pub fn builtin() -> Registry {
        BUILTIN.clone()
    }

    /// The built-in registry, built once per process.
    pub fn shared() -> &'static Registry {
        &BUILTIN
    }

    pub fn from_keys(keys: Vec<Key>) -> Registry {
        Registry { keys }
    }

    /// The row for a dotted key: the row with that exact path, else the first whose `*` pattern matches.
    pub fn get(&self, path: &str) -> Option<&Key> {
        self.keys
            .iter()
            .find(|k| k.path == path)
            .or_else(|| self.keys.iter().find(|k| k.path.contains('*') && path_matches(k.path, path)))
    }

    /// The row for a key as written inside `file` (no `workflow.` prefix in `workflow.toml`).
    pub fn get_in(&self, file: ConfigFile, path: &str) -> Option<&Key> {
        match file {
            ConfigFile::Config => self.get(path).filter(|k| k.file == ConfigFile::Config),
            ConfigFile::Workflow => self.get(&format!("workflow.{path}")).filter(|k| k.file == ConfigFile::Workflow),
        }
    }

    pub fn all(&self) -> &[Key] {
        &self.keys
    }

    /// Every absent tier, help, why or example, in registry order.
    pub fn missing(&self) -> Vec<Missing> {
        let mut missing = Vec::new();
        for key in &self.keys {
            if key.tier.is_none() {
                missing.push(Missing { path: key.path.to_string(), field: "tier" });
            }
            for (field, text) in [("help", &key.help), ("why", &key.why), ("example", &key.example)] {
                if text.trim().is_empty() {
                    missing.push(Missing { path: key.path.to_string(), field });
                }
            }
        }
        missing
    }

    /// The rows of one file.
    pub fn of_file(&self, file: ConfigFile) -> impl Iterator<Item = &Key> {
        self.keys.iter().filter(move |k| k.file == file)
    }
}
