//! The vendor-neutrality check in `settings_index.rs` names exactly nine words.

use std::sync::LazyLock;

// The file sits in tests/ or, once the tests build as one binary, in tests/suite/.
static SOURCE: LazyLock<String> = LazyLock::new(|| {
    let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let path = [tests.join("settings_index.rs"), tests.join("suite").join("settings_index.rs")]
        .into_iter()
        .find(|p| p.is_file())
        .expect("settings_index.rs is in tests/ or tests/suite/");
    std::fs::read_to_string(path).expect("read settings_index.rs")
});
const TEST_FN: &str = "fn no_title_or_keyword_names_an_agent_tool_model_or_vendor()";
const KEPT: [&str; 9] = ["claude", "anthropic", "cursor", "openai", "gpt", "gemini", "opencode", "copilot", "windsurf"];

fn test_function() -> &'static str {
    let from = SOURCE.find(TEST_FN).expect("the neutrality test is in settings_index.rs");
    let rest = &SOURCE[from..];
    let end = rest.find("\n}\n").expect("the test function ends");
    &rest[..end]
}

#[test]
fn neutrality_check_has_exactly_its_nine_names() {
    let body = test_function();
    let at = body.find("const NAMES: ").expect("the test declares NAMES");
    let decl = &body[at..];
    assert!(decl.starts_with("const NAMES: [&str; 9] ="), "NAMES must have type [&str; 9]");
    let open = decl.find("= [").expect("NAMES is an array literal") + 3;
    let close = open + decl[open..].find("];").expect("the array literal ends");
    let found: Vec<&str> = decl[open..close].split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    let want: Vec<String> = KEPT.iter().map(|n| format!("\"{n}\"")).collect();
    assert_eq!(found, want.iter().map(String::as_str).collect::<Vec<_>>());
}

#[test]
fn neutrality_comment_cites_no_private_file() {
    let body = test_function();
    assert!(
        body.lines().any(|l| l.trim() == "// Setting titles and keywords stay vendor-neutral."),
        "the reworded comment is missing"
    );
    assert!(!body.lines().any(|l| l.contains("rule 14")), "a line still cites rule 14");
}
