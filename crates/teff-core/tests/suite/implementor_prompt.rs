use teff_core::protocol::Role;
use teff_core::subagents::builtin_prompt;

const ROLE_FILE: &str = include_str!("../../src/skills/roles/implementor.md");

fn block(text: &str) -> &str {
    let at = text.find("Naming and structure:").expect("the block is present");
    text[at..].trim()
}

#[test]
fn the_role_file_and_the_built_in_line_carry_the_same_block() {
    let file = block(ROLE_FILE);
    let built_in = block(builtin_prompt(Role::Implementor, false));
    assert_eq!(file, built_in);
    assert!(file.ends_with("whether a name is already taken."), "{file}");
}

#[test]
fn the_block_is_short_and_names_the_rules() {
    let text = block(ROLE_FILE);
    assert!(text.split_whitespace().count() <= 100, "{} words", text.split_whitespace().count());
    for needle in ["any", "1,000", "callers, callees"] {
        assert!(text.contains(needle), "{needle}");
    }
}

#[test]
fn the_existing_text_stays_ahead_of_the_block() {
    assert!(ROLE_FILE.contains("You are an implementor. Do the task in the brief, including the hard parts a worker does not take."));
    let built_in = builtin_prompt(Role::Implementor, false);
    assert!(built_in.starts_with("You are an implementor."));
    assert!(built_in.find("call message instead of guessing.").unwrap() < built_in.find("Naming and structure:").unwrap());
}
