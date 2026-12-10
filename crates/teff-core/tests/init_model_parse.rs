use serde_json::json;
use teff_core::index::IndexReport;
use teff_core::init_model::{parse_summary, summary_prompt};
use teff_core::memory::{MemoryType, Staleness};

#[test]
fn summary_validation_table() {
    let valid = parse_summary(r#"[{"content":"A Rust workspace","kind":"fact"},{"content":"Use cargo check","kind":"convention"}]"#).unwrap();
    assert_eq!(valid.len(), 2);
    assert_eq!(valid[0].kind, MemoryType::Fact);
    assert_eq!(valid[1].kind, MemoryType::Convention);
    for memory in valid {
        assert_eq!(memory.sources, ["init"]);
        assert_eq!(memory.origin.as_deref(), Some("init"));
        assert_eq!(memory.confidence, 1.0);
        assert_eq!(memory.staleness, Staleness::Fresh);
        assert!(!memory.compiled);
    }
    let cases = [
        json!([]),
        json!(vec![json!({"content":"x", "kind":"fact"}); 9]),
        json!([{"content":"x".repeat(201), "kind":"fact"}]),
        json!([{"content":"", "kind":"fact"}]),
        json!([{"content":"   ", "kind":"fact"}]),
        json!([{"content":"x", "kind":"preference"}]),
        json!({"content":"x", "kind":"fact"}),
        json!([{"content":"token=abc", "kind":"fact"}]),
        json!([{"content":"API_KEY = abc", "kind":"fact"}]),
        json!([{"content":"Password=abc", "kind":"fact"}]),
        json!([{"content":"client_SECRET=abc", "kind":"fact"}]),
        json!([{"content":"two\nlines", "kind":"fact"}]),
    ];
    for value in cases {
        assert!(
            parse_summary(&value.to_string()).is_err(),
            "accepted {value}"
        );
    }
    assert!(parse_summary("not JSON").is_err());
    assert!(
        parse_summary(&json!([{"content":"é".repeat(200), "kind":"fact"}]).to_string()).is_ok()
    );
}

fn report() -> IndexReport {
    IndexReport {
        files_seen: 2,
        files_indexed: 2,
        files_removed: 0,
        files_failed: 0,
        symbols: 3,
        edges: 1,
        ms: 0,
    }
}

#[test]
fn prompt_is_deterministic_and_reads_only_listed_heads() {
    let tree = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tree.path().join("src/deep")).unwrap();
    for (name, head) in [
        ("Cargo.toml", "cargo head"),
        ("package.json", "package head"),
        ("pyproject.toml", "python head"),
        ("go.mod", "go head"),
        ("pom.xml", "java head"),
        ("README.md", "readme head"),
        ("README.txt", "other readme head"),
        ("TEFF.md", "project instructions"),
        ("AGENTS.md", "agent instructions"),
    ] {
        let text = format!(
            "{head}\n{}AFTER_HEAD_SENTINEL\n",
            "listed line\n".repeat(39)
        );
        std::fs::write(tree.path().join(name), text).unwrap();
    }
    std::fs::write(tree.path().join("src/a.rs"), "SOURCE_CONTENT_SENTINEL").unwrap();
    std::fs::write(tree.path().join("src/deep/b.py"), "OTHER_SOURCE_SENTINEL").unwrap();
    std::fs::write(tree.path().join("other.txt"), "UNLISTED_CONTENT_SENTINEL").unwrap();
    let first = summary_prompt(tree.path(), &report());
    assert_eq!(first, summary_prompt(tree.path(), &report()));
    assert!(first.chars().count() <= 6000);
    for name in [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "pom.xml",
        "README.md",
        "README.txt",
        "TEFF.md",
        "AGENTS.md",
    ] {
        assert!(first.contains(name), "missing {name}: {first}");
    }
    for marker in [
        "AFTER_HEAD_SENTINEL",
        "SOURCE_CONTENT_SENTINEL",
        "OTHER_SOURCE_SENTINEL",
        "UNLISTED_CONTENT_SENTINEL",
    ] {
        assert!(!first.contains(marker), "leaked {marker}");
    }
    assert!(first.contains("src/ 2"));
    assert!(first.contains("src/deep/ 1"));
    assert!(first.contains("rust 1"));
    assert!(first.contains("python 1"));
    assert!(first.contains("3 symbols, 1 edges"));
    std::fs::write(tree.path().join("AGENTS.md"), "界".repeat(7000)).unwrap();
    let capped = summary_prompt(tree.path(), &report());
    assert_eq!(capped.chars().count(), 6000);
    assert_eq!(capped, summary_prompt(tree.path(), &report()));
}
