mod image_support;

use image_support::*;
use serde_json::{Value, json};
use teff_provider::wire::messages::Messages;
use teff_provider::{CacheBoundary, ImageType, Part, WireFormat};

#[test]
fn png_and_jpeg_full_request_and_roles() {
    let adapter = Messages::new(entry(WireFormat::Messages), None).unwrap();
    let body: Value = serde_json::from_str(&adapter.body(&request()).unwrap()).unwrap();
    let mut ordered = content(WireFormat::Messages);
    ordered.as_array_mut().unwrap().swap(1, 2);
    assert_eq!(
        body,
        json!({"model": "fixture-1", "messages": [{"role": "user", "content": ordered}], "max_tokens": 4096, "stream": true})
    );
    check_invalid_roles(|req| adapter.body(req));
}

#[test]
fn image_precedes_text_even_when_the_prompt_text_comes_first() {
    let adapter = Messages::new(entry(WireFormat::Messages), None).unwrap();
    let mut req = request();
    req.messages[0].parts = vec![
        Part::Text("describe".into()),
        Part::Image(image(ImageType::Png)),
    ];
    let body: Value = serde_json::from_str(&adapter.body(&req).unwrap()).unwrap();
    assert_eq!(
        body["messages"][0]["content"],
        json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64(ImageType::Png)}},
            {"type": "text", "text": "describe"},
        ])
    );
}

#[test]
fn image_only_message_accepts_a_cache_boundary() {
    let adapter = Messages::new(entry(WireFormat::Messages), None).unwrap();
    let mut req = request();
    req.messages[0].parts = vec![Part::Image(image(ImageType::Png))];
    req.cache = vec![CacheBoundary::AfterMessage(0)];
    let body: Value = serde_json::from_str(&adapter.body(&req).unwrap()).unwrap();
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
}
