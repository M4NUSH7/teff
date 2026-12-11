//! The retry prompt asks a Text return for plain text, never for JSON.

use teff_core::agents::ReturnShape;
use teff_core::subagents::returns::{retry_prompt, shape_text};

#[test]
fn retry_prompt_for_text_asks_for_plain_text() {
    let prompt = retry_prompt(ReturnShape::Text, "the reply is empty");
    assert!(prompt.contains("plain text"), "{prompt}");
    assert!(!prompt.contains("the JSON only"), "{prompt}");
}

#[test]
fn retry_prompt_for_json_shapes_is_unchanged() {
    let prompt = retry_prompt(ReturnShape::Ranges, "not a JSON object");
    let old = format!(
        "your reply was not valid: not a JSON object; reply with the JSON only, with exactly these fields: {}",
        shape_text(ReturnShape::Ranges)
    );
    assert_eq!(prompt, old);
}
