#![allow(dead_code)]

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use teff_provider::{
    ChatRequest, Image, ImageType, Message, Part, ProviderEntry, ProviderError, Role, WireFormat,
};

pub fn image(kind: ImageType) -> Image {
    let data: &[u8] = match kind {
        ImageType::Png => include_bytes!("../../../teff-core/tests/fixtures/images/red.png"),
        ImageType::Jpeg => include_bytes!("../../../teff-core/tests/fixtures/images/red.jpg"),
        _ => unreachable!(),
    };
    Image {
        kind,
        data: data.into(),
        sha256: String::new(),
        width: 4,
        height: 4,
    }
}

pub fn entry(format: WireFormat) -> ProviderEntry {
    ProviderEntry {
        id: "fixture".into(),
        name: "fixture".into(),
        base_url: "http://127.0.0.1:1".into(),
        key_env: Vec::new(),
        format,
        local: true,
        headers: BTreeMap::new(),
        models: Vec::new(),
    }
}

pub fn request() -> ChatRequest {
    ChatRequest {
        model: "fixture-1".into(),
        messages: vec![Message {
            role: Role::User,
            parts: vec![
                Part::Image(image(ImageType::Png)),
                Part::Text("compare".into()),
                Part::Image(image(ImageType::Jpeg)),
                Part::Text("please".into()),
            ],
        }],
        ..Default::default()
    }
}

pub fn b64(kind: ImageType) -> String {
    STANDARD.encode(&image(kind).data)
}
pub fn url(kind: ImageType) -> String {
    format!("data:{};base64,{}", kind.mime(), b64(kind))
}

pub fn content(format: WireFormat) -> Value {
    let image = |kind: ImageType| match format {
        WireFormat::Messages => {
            json!({"type": "image", "source": {"type": "base64", "media_type": kind.mime(), "data": b64(kind)}})
        }
        WireFormat::ChatCompletions => {
            json!({"type": "image_url", "image_url": {"url": url(kind)}})
        }
        WireFormat::Responses => json!({"type": "input_image", "image_url": url(kind)}),
        WireFormat::Gemini => json!({"inlineData": {"mimeType": kind.mime(), "data": b64(kind)}}),
        WireFormat::Decisions => unreachable!("a decisions provider has no image content"),
    };
    let text = |text| match format {
        WireFormat::Responses => json!({"type": "input_text", "text": text}),
        WireFormat::Gemini => json!({"text": text}),
        _ => json!({"type": "text", "text": text}),
    };
    json!([
        image(ImageType::Png),
        text("compare"),
        image(ImageType::Jpeg),
        text("please")
    ])
}

pub fn check_invalid_roles(body: impl Fn(&ChatRequest) -> Result<String, ProviderError>) {
    for role in [Role::Assistant, Role::Tool] {
        let mut req = request();
        req.messages[0].role = role;
        assert!(matches!(body(&req), Err(ProviderError::BadRequest { .. })));
    }
    let mut req = request();
    req.system = vec![Part::Image(image(ImageType::Png))];
    assert!(matches!(body(&req), Err(ProviderError::BadRequest { .. })));
}
