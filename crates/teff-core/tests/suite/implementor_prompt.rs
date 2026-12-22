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

