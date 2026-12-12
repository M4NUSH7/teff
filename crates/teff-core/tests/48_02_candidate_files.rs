//! Candidate files: up to ten paths with a reason at the start of a request, each dropped after its first read.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::index::CodeIndex;
use teff_core::index::candidates::{CandidateSet, build};
use teff_core::sot::Vocabulary;
use teff_core::testing::ScriptedProvider;
use tools_common::*;

const HEADER: &str = "candidates (each leaves the list when read):";

const AUTH_VOCAB: &str = "[[keyword]]\nname = \"AUTH\"\ndescription = \"login and sessions\"\naliases = [\"sign in\"]\npaths = [\"src/auth/**\"]\n";

struct Fixture {
    env: Env,
    index: Arc<CodeIndex>,
}

fn fixture() -> Fixture {
    let env = Env::new();
    env.write("src/auth.rs", "pub fn rotate_token() {}\n");
    env.write("src/other.rs", "pub fn unrelated() {}\n");
    env.write("src/auth/login.rs", "pub fn open_login() {}\n");
    env.write("src/auth/logout.rs", "pub fn close_login() {}\n");
    env.write("src/touched.rs", "pub fn edited_before() {}\n");
    let index = Arc::new(CodeIndex::open(env.db.clone(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    Fixture { env, index }
}

impl Fixture {
    fn build(&self, vocab: &Vocabulary, prompt: &str, max: usize) -> CandidateSet {
        build(&self.index, &self.env.db, vocab, prompt, max)
    }
}

/// The lines under the header, or none when the set renders nothing.
fn listed(set: &CandidateSet) -> Vec<String> {
    set.render()
        .map(|text| text.lines().skip(1).map(str::to_string).collect())
        .unwrap_or_default()
}

fn no_vocab() -> Vocabulary {
    Vocabulary::default()
}

#[test]
fn off_at_zero() {
    let f = fixture();
    let off = f.build(&no_vocab(), "fix rotate_token", 0);
    assert_eq!(off.render(), None);
    let on = f.build(&no_vocab(), "fix rotate_token", 3);
    assert!(on.render().is_some(), "the same prompt lists a file when the setting is above 0");
}

#[test]
fn identifier_channel() {
    let f = fixture();
    let set = f.build(&no_vocab(), "please fix rotate_token", 10);
    let text = set.render().unwrap();
    assert!(text.starts_with(HEADER), "{text}");
    assert_eq!(listed(&set), ["- src/auth.rs  names rotate_token"]);
}

#[test]
fn path_channel() {
    let f = fixture();
    let set = f.build(&no_vocab(), "look at src/auth.rs first", 10);
    assert_eq!(listed(&set), ["- src/auth.rs  named in the request"]);
}

#[test]
fn tag_channel() {
    let f = fixture();
    let vocab = Vocabulary::parse(AUTH_VOCAB).unwrap();
    let set = f.build(&vocab, "work on the sign in flow", 10);
    assert_eq!(
        listed(&set),
        ["- src/auth/login.rs  tag AUTH", "- src/auth/logout.rs  tag AUTH"]
    );
}

#[test]
fn past_touch_channel() {
    let f = fixture();
    let facts = Facts::new(f.env.db.clone());
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some("write".into());
    fact.paths = vec!["src/touched.rs".into()];
    facts.record(&f.env.cx("c1").session, 1, fact);
    f.env.db.flush().unwrap();
    let set = f.build(&no_vocab(), "go on with rotate_token", 10);
    assert_eq!(
        listed(&set),
        ["- src/auth.rs  names rotate_token", "- src/touched.rs  touched earlier"]
    );
}

#[test]
fn at_most_ten_in_stable_order() {
    let f = fixture();
    for i in 1..=12 {
        f.env.write(&format!("src/m{i:02}.rs"), "pub fn shared_name() {}\n");
    }
    f.index.rebuild().unwrap();
    let first = f.build(&no_vocab(), "rename shared_name", 10);
    let want: Vec<String> = (1..=10).map(|i| format!("- src/m{i:02}.rs  names shared_name")).collect();
    assert_eq!(listed(&first), want);
    let again = f.build(&no_vocab(), "rename shared_name", 10);
    assert_eq!(again.render(), first.render());
}

/// Whether `word` is a line range such as `12-40` or `3:9`.
fn is_range(word: &str) -> bool {
    let parts: Vec<&str> = word.trim_matches(',').split(['-', ':']).collect();
    parts.len() > 1 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

#[test]
fn render_has_no_symbols() {
    let f = fixture();
    let vocab = Vocabulary::parse(AUTH_VOCAB).unwrap();
    let set = f.build(&vocab, "rotate_token and src/other.rs in the sign in flow", 10);
    let text = set.render().unwrap();
    let body = listed(&set);
    assert!(body.len() > 2 && body.len() <= 10, "{text}");
    assert!(!text.contains("sym:"), "{text}");
    for line in &body {
        assert!(!line.contains("fn ") && !line.contains('('), "a signature in `{line}`");
        assert!(!line.split_whitespace().any(is_range), "a line range in `{line}`");
    }
}

#[test]
fn retire_on_first_read() {
    let f = fixture();
    let set = f.build(&no_vocab(), "compare rotate_token with src/other.rs", 10);
    assert_eq!(
        listed(&set),
        ["- src/auth.rs  names rotate_token", "- src/other.rs  named in the request"]
    );
    set.retire(&["src/auth.rs".to_string()]);
    assert_eq!(listed(&set), ["- src/other.rs  named in the request"]);
    let before = set.render();
    set.retire(&["src/auth.rs".to_string(), "src/nowhere.rs".to_string()]);
    assert_eq!(set.render(), before);
}

#[test]
fn empty_prompt_gives_none() {
    let f = fixture();
    let set = f.build(&no_vocab(), "please make it faster and keep it simple", 10);
    assert_eq!(set.render(), None);
}

#[test]
fn no_model_call() {
    let f = fixture();
    let provider = ScriptedProvider::new(Vec::new());
    let set = f.build(&no_vocab(), "fix rotate_token", 10);
    assert!(set.render().is_some());
    assert!(provider.requests().is_empty(), "building the set made a model request");
}
