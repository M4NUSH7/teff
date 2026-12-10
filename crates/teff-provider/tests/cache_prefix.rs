use teff_provider::cache::min_prefix;
use teff_provider::{Capabilities, ModelEntry, Price, WireFormat};

fn model(id: &str, format: WireFormat, caches: bool) -> ModelEntry {
    ModelEntry {
        id: id.into(),
        format,
        base_url: None,
        context: 0,
        max_output: 0,
        price: caches.then_some(Price {
            input: 1.0,
            output: 1.0,
            cache_read: Some(0.1),
            cache_write: None,
        }),
        caps: Capabilities {
            cache_breakpoints: caches,
            ..Default::default()
        },
    }
}

#[test]
fn published_minimums_follow_model_prefixes_across_wires() {
    let rows = [
        ("claude-opus-4-5-20251101", 4096),
        ("claude-opus-4-6", 4096),
        ("claude-opus-4-7-thinking", 2048),
        ("claude-opus-4-8", 1024),
        ("claude-haiku-4-5-20251001", 4096),
        ("claude-3-5-haiku-20241022", 2048),
        ("claude-sonnet-4-6", 1024),
        ("claude-fable-5-1", 512),
        ("claude-mythos-5-1", 512),
        ("claude-mythos-preview", 2048),
        ("claude-opus-5-5", 512),
        ("claude-sonnet-5-5", 512),
        ("claude-sonnet-5", 1024),
        ("claude-haiku-5-5", 512),
    ];
    for (id, expected) in rows {
        assert_eq!(
            min_prefix(&model(id, WireFormat::Messages, true)),
            expected,
            "{id}"
        );
        let routed = format!("anthropic/{}", id.replace("4-", "4."));
        assert_eq!(
            min_prefix(&model(&routed, WireFormat::ChatCompletions, true)),
            expected,
            "{routed}"
        );
    }
    for (id, expected) in [
        ("gemini-2.5-flash", 2048),
        ("gemini-2.5-pro-preview", 2048),
        ("gemini-3.1-pro-preview", 4096),
        ("gemini-3.5-flash", 4096),
        ("gemini-3.6-flash", 4096),
        ("gemini-3.7-flash", 4096),
        ("gemini-3.8-flash", 4096),
        ("gemini-4-argon", 4096),
    ] {
        assert_eq!(
            min_prefix(&model(id, WireFormat::Gemini, true)),
            expected,
            "{id}"
        );
        assert_eq!(
            min_prefix(&model(
                &format!("google/{id}"),
                WireFormat::ChatCompletions,
                true
            )),
            expected,
            "routed {id}"
        );
    }
}

#[test]
fn unknown_models_keep_the_fallback_and_uncached_models_keep_zero() {
    for format in [
        WireFormat::Messages,
        WireFormat::ChatCompletions,
        WireFormat::Responses,
        WireFormat::Gemini,
    ] {
        assert_eq!(min_prefix(&model("unknown/model", format, true)), 1024);
        assert_eq!(
            min_prefix(&model("unknown/haiku-future", format, true)),
            1024
        );
    }
    assert_eq!(
        min_prefix(&model(
            "claude-haiku-4-5",
            WireFormat::ChatCompletions,
            false
        )),
        0
    );
}

#[test]
fn claude_3_haiku_and_at_suffixed_ids_keep_their_minimums() {
    for (id, expected) in [
        ("claude-3-haiku-20240307", 2048),
        ("claude-3-haiku@20240307", 2048),
        ("claude-opus-4-5@20251101", 4096),
        ("claude-haiku-4-5@20251001", 4096),
        ("anthropic/claude-opus-4-5@20251101", 4096),
    ] {
        assert_eq!(
            min_prefix(&model(id, WireFormat::Messages, true)),
            expected,
            "{id}"
        );
    }
}

#[test]
fn provider_prefixed_ids_get_the_minimum_of_the_bare_id() {
    for (id, expected) in [
        ("anthropic.claude-3-haiku-20240307-v1:0", 2048),
        ("us.anthropic.claude-haiku-4-5-20251001-v1:0", 4096),
        ("eu.anthropic.claude-opus-4-5-20251101-v1:0", 4096),
        ("anthropic.claude-sonnet-5-5-v1:0", 512),
        ("vertex_ai/claude-3-5-haiku@20241022", 2048),
        ("anthropic.unknown-model-v1:0", 1024),
    ] {
        assert_eq!(min_prefix(&model(id, WireFormat::Messages, true)), expected, "{id}");
    }
}
