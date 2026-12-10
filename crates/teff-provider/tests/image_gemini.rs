mod image_support;

use image_support::*;
use serde_json::{Value, json};
use teff_provider::WireFormat;
use teff_provider::wire::gemini::Gemini;

#[test]
fn png_and_jpeg_full_request_and_roles() {
    let adapter = Gemini::new(entry(WireFormat::Gemini), None).unwrap();
    let body: Value = serde_json::from_str(&adapter.body(&request()).unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"contents": [{"role": "user", "parts": content(WireFormat::Gemini)}]})
    );
    check_invalid_roles(|req| adapter.body(req));
}
