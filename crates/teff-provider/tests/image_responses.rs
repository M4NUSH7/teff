mod image_support;

use image_support::*;
use serde_json::{Value, json};
use teff_provider::WireFormat;
use teff_provider::wire::responses::Responses;

#[test]
fn png_and_jpeg_full_request_and_roles() {
    let adapter = Responses::new(entry(WireFormat::Responses), None).unwrap();
    let body: Value = serde_json::from_str(&adapter.body(&request()).unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"model": "fixture-1", "input": [{"role": "user", "content": content(WireFormat::Responses)}], "stream": true, "store": false})
    );
    check_invalid_roles(|req| adapter.body(req));
}
