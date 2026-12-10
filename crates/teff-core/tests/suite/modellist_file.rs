//! `modellist.toml`: allowed globs, active ids, the project override and a file that does not
//! parse.

use std::path::{Path, PathBuf};

use teff_core::models::ModelChoice;
use teff_core::modellist::{self, glob_match};
use teff_provider::fallback::ModelKey;

fn choice(provider: &str, model: &str) -> ModelChoice {
    ModelChoice {
        image_input: false,
        key: ModelKey { provider: provider.into(), model: model.into() },
        variant: None,
        context: 0,
        tools: true,
        reasoning: false,
        price: None,
        has_key: true,
    }
}

fn keys(choices: &[ModelChoice]) -> Vec<String> {
    choices.iter().map(|c| c.key.to_string()).collect()
}

struct Files {
    dir: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        Files { dir: tempfile::tempdir().unwrap() }
    }
    fn user(&self) -> PathBuf {
        self.dir.path().join("user.toml")
    }
    fn project(&self) -> PathBuf {
        self.dir.path().join("project.toml")
    }
    fn put(&self, path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }
}

fn all() -> Vec<ModelChoice> {
    vec![
        choice("a", "alpha-1"),
        choice("a", "alpha-2"),
        choice("a", "beta-1"),
        choice("b", "alpha-1"),
        choice("b", "gamma"),
    ]
}

#[test]
fn a_star_matches_any_run_of_characters_and_nothing_else_is_special() {
    assert!(glob_match("*", ""));
    assert!(glob_match("*", "anything/at:all"));
    assert!(glob_match("a-*", "a-1"));
    assert!(glob_match("a-*", "a-"));
    assert!(!glob_match("a-*", "b-a-1"));
    assert!(glob_match("*-free", "vendor/x-free"));
    assert!(glob_match("*:free", "vendor/x:free"));
    assert!(glob_match("v/*/x", "v/a/b/x"));
    assert!(glob_match("a*b*c", "aXXbYYc"));
    assert!(!glob_match("a*b*c", "aXXcYYb"));
    assert!(!glob_match("ab*b", "ab"), "the pieces may not overlap");
    assert!(glob_match("exact", "exact"));
    assert!(!glob_match("exact", "exact-2"));
    assert!(!glob_match("Alpha*", "alpha-1"), "case-sensitive");
    assert!(glob_match("gpt-4.1*", "gpt-4.1-mini"));
    assert!(!glob_match("gpt-4.1", "gpt-4x1"), "a dot is a dot");
    assert!(glob_match("a[1]*", "a[1]-x"), "brackets are literal");
    assert!(!glob_match("a?", "ab"), "a question mark is literal");
}

#[test]
fn a_provider_with_no_table_shows_every_model_and_a_missing_file_says_nothing() {
    let files = Files::new();
    let loaded = modellist::load(&files.user(), &files.project());
    assert!(loaded.notices.is_empty());
    assert_eq!(keys(&loaded.list.apply(all())), keys(&all()));

    files.put(&files.user(), "[providers.a]\nmodels = [\"alpha-*\"]\n");
    let loaded = modellist::load(&files.user(), &files.project());
    assert_eq!(keys(&loaded.list.apply(all())), ["a/alpha-1", "a/alpha-2", "b/alpha-1", "b/gamma"]);
}

#[test]
fn active_ids_come_first_and_show_even_when_models_does_not_match_them() {
    let files = Files::new();
    files.put(
        &files.user(),
        "[providers.a]\nmodels = [\"alpha-*\"]\nactive = [\"beta-1\", \"alpha-2\", \"not-listed\"]\n",
    );
    let loaded = modellist::load(&files.user(), &files.project());
    assert!(loaded.list.allows("a", "beta-1"), "active overrides a models list that misses it");
    assert!(!loaded.list.allows("a", "other"));
    assert_eq!(
        keys(&loaded.list.apply(all())),
        ["a/beta-1", "a/alpha-2", "a/alpha-1", "b/alpha-1", "b/gamma"],
        "active in its own order, then the rest in the given order; an unlisted active id adds nothing"
    );
}

#[test]
fn a_table_with_only_active_lists_those_first_and_still_shows_the_rest() {
    let files = Files::new();
    files.put(&files.user(), "[providers.b]\nactive = [\"gamma\"]\n");
    let loaded = modellist::load(&files.user(), &files.project());
    assert_eq!(
        keys(&loaded.list.apply(all())),
        ["b/gamma", "a/alpha-1", "a/alpha-2", "a/beta-1", "b/alpha-1"]
    );
}

#[test]
fn an_empty_models_list_shows_nothing_for_that_provider() {
    let files = Files::new();
    files.put(&files.user(), "[providers.a]\nmodels = []\n");
    let loaded = modellist::load(&files.user(), &files.project());
    assert_eq!(keys(&loaded.list.apply(all())), ["b/alpha-1", "b/gamma"]);
    assert!(loaded.notices.is_empty());
}

#[test]
fn a_project_table_replaces_the_user_table_for_that_provider_only() {
    let files = Files::new();
    files.put(
        &files.user(),
        "[providers.a]\nmodels = [\"alpha-*\"]\nactive = [\"alpha-2\"]\n[providers.b]\nmodels = [\"gamma\"]\n",
    );
    files.put(&files.project(), "[providers.a]\nmodels = [\"beta-*\"]\n");
    let loaded = modellist::load(&files.user(), &files.project());
    assert_eq!(
        keys(&loaded.list.apply(all())),
        ["a/beta-1", "b/gamma"],
        "a: the project table (no active), b: the user table"
    );
}

#[test]
fn a_file_that_does_not_parse_is_ignored_with_one_notice_and_every_model_shows() {
    let files = Files::new();
    files.put(&files.user(), "[providers.a\nmodels = [\"alpha-*\"]\n");
    let loaded = modellist::load(&files.user(), &files.project());
    assert_eq!(loaded.notices.len(), 1, "{:?}", loaded.notices);
    assert!(loaded.notices[0].contains("user.toml"), "{:?}", loaded.notices);
    assert_eq!(keys(&loaded.list.apply(all())), keys(&all()));

    // A wrong type is a parse failure too, and the other file still counts.
    files.put(&files.user(), "[providers.a]\nmodels = \"alpha-*\"\n");
    files.put(&files.project(), "[providers.b]\nmodels = [\"gamma\"]\n");
    let loaded = modellist::load(&files.user(), &files.project());
    assert_eq!(loaded.notices.len(), 1);
    assert_eq!(keys(&loaded.list.apply(all())), ["a/alpha-1", "a/alpha-2", "a/beta-1", "b/gamma"]);
}

#[test]
fn loading_never_writes_either_file() {
    let files = Files::new();
    modellist::load(&files.user(), &files.project());
    assert!(!files.user().exists() && !files.project().exists());
    let bad = "not [ toml";
    files.put(&files.user(), bad);
    modellist::load(&files.user(), &files.project());
    assert_eq!(std::fs::read_to_string(files.user()).unwrap(), bad);
    assert!(!files.project().exists());
}
