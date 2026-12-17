//! Shared setup for the `config_*` integration tests: a temporary global directory and project.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use teff_core::config::layers::{self, LayerKind, Layered};
use teff_core::config::rules::ValueKind;
use teff_core::config::schema::{ConfigFile, Key, KeyKind, Registry, Strict};
use teff_core::config::{self, Library, ProjectRef, Settings, Sources, TeffHome};
use tempfile::TempDir;

pub fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/config")
        .join(rel)
}

pub fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A global directory and a project folder inside one temporary folder. Nothing outside it is
/// touched.
pub struct Env {
    _tmp: TempDir,
    pub home: TeffHome,
    pub project: ProjectRef,
    pub library: Library,
}

impl Env {
    /// Both folders empty.
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home_dir = tmp.path().join("home");
        let project_dir = tmp.path().join("project");
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Self {
            _tmp: tmp,
            home,
            project,
            library,
        }
    }

    /// Copies fixture folders into the global directory and the project.
    pub fn with_fixtures(home: Option<&str>, project: Option<&str>) -> Self {
        let env = Self::new();
        if let Some(name) = home {
            copy_dir(&fixture(name), env.home.root());
        }
        if let Some(name) = project {
            copy_dir(&fixture(name), env.root());
        }
        env
    }

    pub fn root(&self) -> &Path {
        &self.project.root
    }

    pub fn write_home(&self, rel: &str, text: &str) -> PathBuf {
        write(&self.home.root().join(rel), text)
    }

    pub fn write_project(&self, rel: &str, text: &str) -> PathBuf {
        write(&self.root().join(rel), text)
    }

    pub fn load(&self) -> (Settings, Sources) {
        self.try_load().unwrap()
    }

    pub fn try_load(&self) -> config::Result<(Settings, Sources)> {
        config::load_with_sources(&self.home, &self.project, &self.library, self.root())
    }

    /// The settings with `--set` pairs as the session layer.
    pub fn try_load_session(&self, session: &[(&str, &str)]) -> config::Result<(Settings, Sources)> {
        config::load_with_session(&self.home, &self.project, &self.library, self.root(), &pairs(session))
    }

    /// Every layer against `registry`, the project's surface approved.
    pub fn layers(&self, session: &[(&str, &str)], registry: &Registry) -> config::Result<Layered> {
        layers::load_layers_trusted(&self.home, self.root(), &pairs(session), registry)
    }

    /// Writes the global `workflow.toml`.
    pub fn global_toml(&self, text: &str) -> PathBuf {
        self.write_home("workflow.toml", text)
    }

    /// Writes the project `workflow.toml`.
    pub fn project_toml(&self, text: &str) -> PathBuf {
        self.write_project(".teff/workflow.toml", text)
    }

    /// Approves whatever the project's trusted surface is now.
    pub fn approve(&self) {
        let hash = config::trust_hash(self.root()).expect("the project has a trusted surface");
        config::approve(&self.library, &self.project, &hash).unwrap();
    }
}

pub fn pairs(session: &[(&str, &str)]) -> Vec<(String, String)> {
    session.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// A registry row for a workflow key with the given lock strictness.
pub fn row(path: &'static str, kind: ValueKind, strict: Strict) -> Key {
    Key {
        path,
        file: ConfigFile::Workflow,
        kind: KeyKind(kind),
        default: None,
        range: None,
        template: false,
        lockable: strict != Strict::None,
        enforce: false,
        strict,
        trust: false,
        hidden: false,
        doc: "",
        tier: None,
        help: String::new(),
        why: String::new(),
        example: String::new(),
        stops: Vec::new(),
    }
}

/// The lockable keys the layer tests use: one per strictness kind.
pub fn lock_registry() -> Registry {
    Registry::from_keys(vec![
        row("workflow.review.diff_check", ValueKind::Choice(&["off", "warn", "block"]), Strict::Enforce),
        row("workflow.budget.session_usd", ValueKind::Float { min: 0.0, max: 10_000.0 }, Strict::Lower),
        row("workflow.gate.pass", ValueKind::Float { min: 0.0, max: 1.0 }, Strict::Higher),
        row("workflow.git.protect_default", ValueKind::Bool, Strict::Bool(true)),
        row("workflow.git.protect", ValueKind::Text, Strict::Subset),
        row("workflow.git.base", ValueKind::Text, Strict::None),
    ])
}

/// The value and layer of `key`, panicking when no layer has it.
pub fn got(layered: &Layered, key: &str) -> (toml::Value, LayerKind) {
    let (v, o) = layered.get(key).unwrap_or_else(|| panic!("{key} has no value"));
    (v.clone(), o.layer)
}

/// Writes `text` to `path` and returns the path with one separator style, as the loader builds it.
pub fn write(path: &Path, text: &str) -> PathBuf {
    let path: PathBuf = path.components().collect();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}
