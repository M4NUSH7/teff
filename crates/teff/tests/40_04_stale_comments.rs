//! Three command headers say what is true and cite no plan section.

const PROVIDER: &str = include_str!("../src/cmd/provider.rs");
const GATE: &str = include_str!("../src/cmd/gate.rs");
const MCP: &str = include_str!("../src/cmd/mcp.rs");

#[test]
fn provider_header_no_longer_says_keys_are_never_written_to_a_file() {
    assert!(!PROVIDER.contains("nothing here writes one to a file"));
}

#[test]
fn provider_header_names_the_credentials_file() {
    let head: Vec<&str> = PROVIDER.lines().take(6).collect();
    let head = head.join("\n");
    assert!(head.contains("credentials file"), "the first six lines must say `credentials file`");
    assert!(head.contains("OsVault"), "the first six lines must name `OsVault`");
}

#[test]
fn three_headers_cite_no_plan_section() {
    for (name, text) in [("provider.rs", PROVIDER), ("gate.rs", GATE), ("mcp.rs", MCP)] {
        for cite in ["plan section", "plan's section", "plan 8.3"] {
            assert!(!text.contains(cite), "{name} still has `{cite}`");
        }
    }
}
