//! The hard compaction share is checked against the effective values over every config layer.

use std::path::PathBuf;

use teff_core::config::{self, ConfigError, Settings, Target};
use teff_store::{Library, TeffHome};

struct Home {
    _tmp: tempfile::TempDir,
    home: TeffHome,
    project: teff_store::ProjectRef,
    library: Library,
}

impl Home {
    fn new() -> Home {
        let tmp = tempfile::tempdir().unwrap();
        let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(project_dir.join(".teff")).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Home { _tmp: tmp, home, project, library }
    }

    fn global(&self, body: &str) {
        std::fs::write(self.home.config_toml(), body).unwrap();
    }

    fn project_file(&self, body: &str) {
        std::fs::write(self.project.root.join(".teff").join("config.toml"), body).unwrap();
    }

    fn set_project(&self, key: &str, value: &str) -> Result<PathBuf, ConfigError> {
        config::set(&self.home, &self.project, key, value, Target::Project)
    }

    fn load(&self) -> Settings {
        config::load_with_sources(&self.home, &self.project, &self.library, &self.project.root).unwrap().0
    }
}

fn shares(settings: &Settings) -> (f64, f64) {
    (settings.config.context.compact_at, settings.config.context.compact_hard)
}

fn naming_both(settings: &Settings) -> usize {
    settings.warnings.iter().filter(|w| w.contains("context.compact_hard") && w.contains("context.compact_at")).count()
}

#[test]
fn global_hard_allows_project_at() {
    let env = Home::new();
    env.global("[context]\ncompact_hard = 0.99\n");
    env.project_file("[context]\ncompact_at = 0.95\n");
    let settings = env.load();
    assert_eq!(shares(&settings), (0.95, 0.99));
    let named: Vec<&String> =
        settings.warnings.iter().filter(|w| w.contains("context.compact_hard") || w.contains("context.compact_at")).collect();
    assert!(named.is_empty(), "{named:?}");
}

#[test]
fn split_layers_below_is_refused() {
    let env = Home::new();
    env.global("[context]\ncompact_at = 0.8\n");
    env.project_file("[context]\ncompact_hard = 0.7\n");
    let settings = env.load();
    assert_eq!(shares(&settings), (0.6, 0.9));
    assert_eq!(naming_both(&settings), 1, "{:?}", settings.warnings);
}

#[test]
fn set_reads_the_other_layer() {
    let env = Home::new();
    env.global("[context]\ncompact_hard = 0.99\n");
    env.set_project("context.compact_at", "0.95").expect("0.95 is not below the effective 0.99");
    assert_eq!(shares(&env.load()), (0.95, 0.99));
}

#[test]
fn set_against_default_still_refused() {
    let env = Home::new();
    let err = env.set_project("context.compact_at", "0.95").unwrap_err();
    assert!(matches!(err, ConfigError::Invalid { .. }), "{err}");
    let text = err.to_string();
    assert!(text.contains("context.compact_hard") && text.contains("context.compact_at"), "{text}");
}
