use teff_core::context::{DESCRIPTIVE_PROMPT, EFFICIENT_PROMPT};

#[test]
fn prompts_carry_no_markup() {
    for (name, prompt) in [("efficient", EFFICIENT_PROMPT), ("descriptive", DESCRIPTIVE_PROMPT)] {
        assert!(!prompt.contains("<!--"), "{name}: carries an HTML comment");
        assert!(!prompt.contains("[SOT:"), "{name}: carries a source-index tag");
    }
}
