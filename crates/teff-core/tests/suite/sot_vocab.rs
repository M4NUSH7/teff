//! `sot.toml` load and save, the prompt block, the tag scanner, `check_write`, the path rule
//! and `assign`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_core::sot::{
    AssignItem, ItemKind, Keyword, KeywordOracle, SotError, SotState, Vocabulary, apply_edit,
    check_write, deny_reason, prompt_block, tags_in,
};
use teff_store::Db;

const FIXTURE: &str = include_str!("../fixtures/sot/basic.toml");

fn project(text: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(root.join(".teff")).unwrap();
    if let Some(t) = text {
        std::fs::write(root.join(".teff/sot.toml"), t).unwrap();
    }
    (tmp, root)
}

fn kw(name: &str, active: bool, paths: &[&str]) -> Keyword {
    Keyword {
        name: name.into(),
        description: format!("about {name}"),
        active,
        paths: paths.iter().map(|p| (*p).to_string()).collect(),
    }
}

fn vocab(keywords: &[Keyword]) -> Vocabulary {
    let mut v = Vocabulary::default();
    for k in keywords {
        v.add(k.clone()).unwrap();
    }
    v
}

fn read(root: &Path) -> String {
    std::fs::read_to_string(root.join(".teff/sot.toml")).unwrap()
}

// ---- load and save ----

#[test]
fn load_reads_keywords_in_file_order_and_settings() {
    let (_t, root) = project(Some(FIXTURE));
    let v = Vocabulary::load(&root).unwrap();
    let names: Vec<&str> = v.all().iter().map(|k| k.name.as_str()).collect();
    assert_eq!(names, ["LEGACY", "AUTH", "BILLING"]);
    assert!(!v.is_active("LEGACY"));
    assert!(v.is_active("AUTH"));
    assert_eq!(v.get("AUTH").unwrap().paths, ["src/auth/**"]);
    assert!(v.settings().new_file_tag);
    assert_eq!(v.active().count(), 2);
}

#[test]
fn a_missing_file_is_an_empty_vocabulary() {
    let (_t, root) = project(None);
    let v = Vocabulary::load(&root).unwrap();
    assert!(v.is_empty());
    assert!(!v.is_broken());
}

fn load_error(text: &str) -> SotError {
    let (_t, root) = project(Some(text));
    Vocabulary::load(&root).unwrap_err()
}

#[test]
fn validation_names_line_and_column() {
    let cases = [
        ("[[keyword]]\nname = \"auth\"\ndescription = \"x\"\n", "not a keyword name", 2),
        ("[[keyword]]\nname = \"A23456789012345678901234567890123\"\ndescription = \"x\"\n", "not a keyword name", 2),
        ("[[keyword]]\nname = \"AUTH\"\ndescription = \"\"\n", "1 to 120", 3),
        (&format!("[[keyword]]\nname = \"AUTH\"\ndescription = \"{}\"\n", "x".repeat(121)), "1 to 120", 3),
        ("[[keyword]]\nname = \"AUTH\"\ndescription = \"x\"\nstate = \"on\"\n", "active or inactive", 4),
        ("[[keyword]]\nname = \"AUTH\"\ndescription = \"x\"\npaths = [\"src/[\"]\n", "bad glob", 4),
        ("[[keyword]]\nname = \"AUTH\"\ndescription = \"x\"\n\n[[keyword]]\nname = \"AUTH\"\ndescription = \"y\"\n", "defined twice", 5),
        ("[[keyword]]\nname = \"AUTH\"\n", "needs a `description`", 1),
        ("[[keyword]\nname = 1\n", "", 1),
        ("[settings]\nnew_file_tag = \"yes\"\n", "true or false", 2),
    ];
    for (text, want, line) in cases {
        match load_error(text) {
            SotError::File { line: got, column, message } => {
                assert!(message.contains(want), "{text:?}: {message}");
                assert_eq!(got, line, "{text:?}: {message}");
                assert!(column >= 1);
            }
            other => panic!("{text:?}: {other:?}"),
        }
    }
    let shown = load_error("[[keyword]]\nname = \"auth\"\ndescription = \"x\"\n").to_string();
    assert!(shown.starts_with(".teff/sot.toml line 2, column "), "{shown}");
}

#[test]
fn a_broken_file_warns_and_yields_an_empty_vocabulary_never_saved_over() {
    let (_t, root) = project(Some("[[keyword]]\nname = \"bad\"\n"));
    let state = SotState::load(root.clone(), None);
    let warning = state.warning().unwrap();
    assert!(warning.contains("line 2") && warning.contains("empty"), "{warning}");
    let v = state.snapshot();
    assert!(v.is_empty() && v.is_broken());
    assert!(check_write(&v, "src/a.rs", None, "// [SOT:NOPE]\n").is_empty(), "a typo blocks nothing");
    assert_eq!(state.update(|v| v.add(kw("AUTH", true, &[]))), Err(SotError::Broken));
    assert_eq!(read(&root), "[[keyword]]\nname = \"bad\"\n", "the broken file is untouched");
}

#[test]
fn save_keeps_comments_and_order() {
    let (_t, root) = project(Some(FIXTURE));
    let mut v = Vocabulary::load(&root).unwrap();
    v.set_state("LEGACY", true).unwrap();
    v.set_description("AUTH", "Login and sessions").unwrap();
    v.set_paths("BILLING", vec!["src/billing/**".into(), " lib/pay/* ".into()]).unwrap();
    v.add(kw("SEARCH", true, &["src/search/**"])).unwrap();
    v.rename("BILLING", "PAYMENTS").unwrap();
    v.save(&root).unwrap();
    let text = read(&root);
    for comment in ["# Project vocabulary.", "# legacy code, kept for reference", "# who may sign in"] {
        assert!(text.contains(comment), "{comment} lost:\n{text}");
    }
    let again = Vocabulary::load(&root).unwrap();
    let names: Vec<&str> = again.all().iter().map(|k| k.name.as_str()).collect();
    assert_eq!(names, ["LEGACY", "AUTH", "PAYMENTS", "SEARCH"]);
    assert!(again.is_active("LEGACY"));
    assert_eq!(again.get("AUTH").unwrap().description, "Login and sessions");
    assert_eq!(again.get("PAYMENTS").unwrap().paths, ["src/billing/**", "lib/pay/*"]);
    assert!(text.contains("[settings]\nnew_file_tag = true"), "[settings] survives:\n{text}");
    let legacy = text.find("LEGACY").unwrap();
    let auth = text.find("\"AUTH\"").unwrap();
    assert!(legacy < auth, "order kept:\n{text}");

    let mut v = again;
    v.remove("SEARCH").unwrap();
    v.set_paths("PAYMENTS", Vec::new()).unwrap();
    v.save(&root).unwrap();
    let again = Vocabulary::load(&root).unwrap();
    assert!(again.get("SEARCH").is_none());
    assert!(again.get("PAYMENTS").unwrap().paths.is_empty());
}

#[test]
fn edits_validate() {
    let mut v = vocab(&[kw("AUTH", true, &[])]);
    assert!(matches!(v.add(kw("AUTH", true, &[])), Err(SotError::Invalid(m)) if m.contains("already")));
    assert!(v.add(kw("bad", true, &[])).is_err());
    assert!(v.add(kw("GLOB", true, &["a/[b"])).is_err());
    assert!(v.set_description("AUTH", "").is_err());
    assert!(v.set_state("NOPE", true).is_err());
    assert!(v.rename("AUTH", "lower").is_err());
    v.add(kw("BILLING", true, &[])).unwrap();
    assert!(v.rename("AUTH", "BILLING").is_err());
    assert!(v.set_paths("AUTH", vec!["[".into()]).is_err());
    assert_eq!(v.all().len(), 2);
}

#[test]
fn a_new_file_saves_into_a_new_teff_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let v = vocab(&[kw("AUTH", true, &["src/auth/**"])]);
    v.save(&root).unwrap();
    let again = Vocabulary::load(&root).unwrap();
    assert_eq!(again.all(), v.all());
}

// ---- prompt block ----

#[test]
fn prompt_block_lists_active_keywords_in_name_order() {
    let v = vocab(&[kw("ZETA", true, &[]), kw("OLD", false, &[]), kw("ALPHA", true, &[])]);
    assert_eq!(
        prompt_block(&v).unwrap(),
        "vocabulary (tag files with [SOT:KEYWORD]; use these words, not synonyms):\n\
         ALPHA: about ALPHA\nZETA: about ZETA"
    );
    assert_eq!(prompt_block(&Vocabulary::default()), None);
    assert_eq!(prompt_block(&vocab(&[kw("OLD", false, &[])])), None);
}

// ---- tags and the write check ----

#[test]
fn tags_are_found_with_their_lines_case_sensitively() {
    let text = "// [SOT:AUTH] [SOT:BILLING]\nfn x() {}\n# [sot:AUTH] [SOT:] [SOT:A-B] [SOT:lower]\n";
    assert_eq!(
        tags_in(text),
        vec![(1, "AUTH".into()), (1, "BILLING".into()), (3, "lower".into())]
    );
}

fn reasons(v: &Vocabulary, rel: &str, old: Option<&str>, new: &str) -> Vec<String> {
    check_write(v, rel, old, new).into_iter().map(|x| x.reason).collect()
}

#[test]
fn check_write_flags_unknown_and_inactive_tags_anywhere_in_the_file() {
    let v = vocab(&[kw("AUTH", true, &[]), kw("LEGACY", false, &[])]);
    let found = check_write(&v, "src\\a.rs", Some(""), "// [SOT:AUTH]\nx\n// [SOT:NOPE]\n// [SOT:LEGACY]\n");
    assert_eq!(found.len(), 2);
    assert_eq!((found[0].line, found[0].tag.as_deref(), found[0].reason.as_str()), (3, Some("NOPE"), "unknown keyword"));
    assert_eq!((found[1].line, found[1].reason.as_str()), (4, "inactive keyword"));
    assert_eq!(found[0].path, "src/a.rs");
    assert!(reasons(&v, "src/a.rs", Some("old"), "// [SOT:AUTH]\n").is_empty());
    assert_eq!(
        deny_reason(&found),
        "sot: src/a.rs:3 unknown keyword [SOT:NOPE]; sot: src/a.rs:4 inactive keyword [SOT:LEGACY]"
    );
}

#[test]
fn a_denial_names_three_violations() {
    let v = vocab(&[kw("AUTH", true, &[])]);
    let found = check_write(&v, "a.rs", Some(""), "[SOT:A]\n[SOT:B]\n[SOT:C]\n[SOT:D]\n");
    let reason = deny_reason(&found);
    assert_eq!(reason.matches("sot: ").count(), 3);
    assert!(reason.ends_with("; and 1 more"), "{reason}");
}

#[test]
fn new_code_and_doc_files_need_a_tag_in_their_first_20_lines() {
    let v = vocab(&[kw("AUTH", true, &[])]);
    let need = "new file needs a [SOT:...] tag";
    for rel in ["src/a.rs", "web/x.tsx", "app.py", "README.md", "notes.txt", "doc/x.rst", "a.adoc", "m.markdown"] {
        assert_eq!(reasons(&v, rel, None, "no tag\n"), [need], "{rel}");
    }
    let late = format!("{}// [SOT:AUTH]\n", "line\n".repeat(20));
    assert_eq!(reasons(&v, "src/a.rs", None, &late), [need], "line 21 is too late");
    let in_time = format!("{}// [SOT:AUTH]\n", "line\n".repeat(19));
    assert!(reasons(&v, "src/a.rs", None, &in_time).is_empty(), "line 20 counts");
    // Exempt: an existing file, a non-code file.
    assert!(reasons(&v, "src/a.rs", Some("old"), "no tag\n").is_empty());
    for rel in ["Cargo.toml", "data.json", "logo.svg", "Makefile"] {
        assert!(reasons(&v, rel, None, "no tag\n").is_empty(), "{rel}");
    }
}

#[test]
fn the_new_file_rule_can_be_switched_off_and_needs_a_vocabulary() {
    let off = Vocabulary::parse(
        "[settings]\nnew_file_tag = false\n\n[[keyword]]\nname = \"AUTH\"\ndescription = \"x\"\n",
    )
    .unwrap();
    assert!(reasons(&off, "src/a.rs", None, "no tag\n").is_empty());
    assert_eq!(reasons(&off, "src/a.rs", None, "[SOT:NOPE]\n"), ["unknown keyword"], "tags still checked");
    let empty = Vocabulary::default();
    assert!(reasons(&empty, "src/a.rs", None, "no tag\n[SOT:NOPE]\n").is_empty(), "empty vocabulary exempt");
    let inactive_only = vocab(&[kw("OLD", false, &[])]);
    assert!(reasons(&inactive_only, "src/a.rs", None, "no tag\n").is_empty(), "nothing to tag with");
}

#[test]
fn apply_edit_matches_the_edit_tool() {
    assert_eq!(apply_edit("a b a", "b", "c", false).as_deref(), Some("a c a"));
    assert_eq!(apply_edit("a b a", "a", "c", false), None, "two matches");
    assert_eq!(apply_edit("a b a", "a", "c", true).as_deref(), Some("c b c"));
    assert_eq!(apply_edit("a b", "z", "c", false), None);
    assert_eq!(apply_edit("x\r\ny\r\n", "x\ny", "x\nz", false).as_deref(), Some("x\r\nz\r\n"));
}

// ---- path rule and assignment ----

#[test]
fn tags_for_path_returns_matching_active_keywords_sorted() {
    let v = vocab(&[
        kw("ZED", true, &["src/**"]),
        kw("AUTH", true, &["src/auth/**"]),
        kw("OLD", false, &["src/**"]),
        kw("TOP", true, &["src/*"]),
    ]);
    assert_eq!(v.tags_for_path("src/auth/login.rs"), ["AUTH", "ZED"]);
    assert_eq!(v.tags_for_path("./src\\main.rs"), ["TOP", "ZED"]);
    assert!(v.tags_for_path("docs/a.md").is_empty());
}

struct Oracle {
    answer: Option<String>,
    seen: Mutex<Vec<(String, Vec<String>)>>,
}

impl KeywordOracle for Oracle {
    fn pick<'a>(&'a self, item: &'a AssignItem, active: &'a [Keyword]) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let names = active.iter().map(|k| k.name.clone()).collect();
            self.seen.lock().unwrap().push((item.reference.clone(), names));
            self.answer.clone()
        })
    }
}

fn item(kind: ItemKind, reference: &str, path: Option<&str>) -> AssignItem {
    AssignItem {
        kind,
        reference: reference.into(),
        path: path.map(str::to_owned),
        text: "text".into(),
        symbols: Vec::new(),
    }
}

fn untagged_rows(db: &Db) -> Vec<(String, String)> {
    db.flush().unwrap();
    db.read(|c| {
        let mut stmt = c.prepare("SELECT kind, ref FROM sot_untagged ORDER BY kind, ref")?;
        let rows = stmt.query_map((), |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn assign_uses_the_path_rule_then_the_oracle_then_the_untagged_list() {
    let (tmp, root) = project(None);
    let db = Arc::new(Db::open(&tmp.path().join("teff.db")).unwrap());
    let v = vocab(&[kw("AUTH", true, &["src/auth/**"]), kw("BILLING", true, &[]), kw("OLD", false, &[])]);
    let state = SotState::new(root, v, Some(db.clone()), None);

    // No oracle: the path rule, else untagged.
    assert_eq!(state.assign(&item(ItemKind::File, "src/auth/a.rs", Some("src/auth/a.rs"))).await.as_deref(), Some("AUTH"));
    assert_eq!(state.assign(&item(ItemKind::Decision, "d1", None)).await, None);

    let oracle = Arc::new(Oracle {
        answer: Some("BILLING".into()),
        seen: Mutex::new(Vec::new()),
    });
    state.set_oracle(oracle.clone());
    assert_eq!(state.assign(&item(ItemKind::File, "src/auth/b.rs", Some("src/auth/b.rs"))).await.as_deref(), Some("AUTH"), "path rule first");
    assert!(oracle.seen.lock().unwrap().is_empty(), "the oracle is not asked when a path matches");
    assert_eq!(state.assign(&item(ItemKind::Memory, "m1", None)).await.as_deref(), Some("BILLING"));
    assert_eq!(oracle.seen.lock().unwrap()[0].1, ["AUTH", "BILLING"], "active keywords only");
    // The decision is tagged now, so it leaves the list.
    assert_eq!(state.assign(&item(ItemKind::Decision, "d1", None)).await.as_deref(), Some("BILLING"));

    state.set_oracle(Arc::new(Oracle {
        answer: Some("OLD".into()),
        seen: Mutex::new(Vec::new()),
    }));
    assert_eq!(state.assign(&item(ItemKind::File, "docs/x.md", Some("docs/x.md"))).await, None, "an inactive pick is no pick");
    assert_eq!(untagged_rows(&db), [("file".to_string(), "docs/x.md".to_string())]);
}
