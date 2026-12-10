mod image_support;

use image_support::*;
use serde_json::{Value, json};
use teff_provider::{CacheBoundary, ChatCompletions, ImageType, Part, WireFormat};

#[test]
fn png_and_jpeg_full_request_and_roles() {
    let adapter = ChatCompletions::new(entry(WireFormat::ChatCompletions), None).unwrap();
    let body: Value = serde_json::from_str(&adapter.body(&request()).unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"model": "fixture-1", "messages": [{"role": "user", "content": content(WireFormat::ChatCompletions)}], "stream": true, "stream_options": {"include_usage": true}})
    );
    check_invalid_roles(|req| adapter.body(req));
}

#[test]
fn openrouter_image_message_marks_only_its_last_part() {
    let mut provider = entry(WireFormat::ChatCompletions);
    provider.id = "openrouter".into();
    provider.base_url = "https://openrouter.ai/api/v1".into();
    let adapter = ChatCompletions::new(provider, None).unwrap();
    for parts in [
        vec![
            Part::Image(image(ImageType::Png)),
            Part::Text("describe".into()),
        ],
        vec![
            Part::Text("describe".into()),
            Part::Image(image(ImageType::Png)),
        ],
        vec![Part::Image(image(ImageType::Png))],
    ] {
        let mut req = request();
        req.model = "anthropic/fixture".into();
        req.messages[0].parts = parts;
        req.cache = vec![CacheBoundary::AfterMessage(0)];
        let body: Value = serde_json::from_str(&adapter.body(&req).unwrap()).unwrap();
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(
            content.last().unwrap()["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert!(
            content[..content.len() - 1]
                .iter()
                .all(|p| p.get("cache_control").is_none())
        );
    }
}
