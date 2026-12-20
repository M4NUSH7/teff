//! Frozen tests of two user pages: the command that shows config origins, and what the decisions pane shows of a key.

use std::fs;
use std::path::Path;

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

#[test]
fn the_readme_names_the_command_that_shows_origins() {
    let readme = read("README.md");
    assert!(readme.contains("teff config --origin"), "README.md does not name `teff config --origin`");
    assert!(!readme.contains("config show"), "README.md still names `config show`");
}

#[test]
fn the_decisions_page_says_what_the_pane_shows_of_a_key() {
    let page = read("docs/decisions.md");
    let shown = "The pane shows a saved key masked, its first characters and its last four, as /providers does; the key itself is never shown.";
    assert!(page.contains(shown), "docs/decisions.md lacks the sentence: {shown}");
    assert!(!page.contains("A key is never shown on the screen."), "docs/decisions.md still has the old sentence");
}
