//! 46-04a: `Effort::None` and the form each wire sends for it; the three older levels send what they sent before.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use teff_provider::catalogue::embedded;
use teff_provider::wire::gemini::Gemini;
use teff_provider::wire::messages::Messages;
use teff_provider::wire::responses::Responses;
use teff_provider::{ChatCompletions, ChatRequest, Effort, Message, ProviderEntry, ProviderSettings, Registry, WireFormat};

const OLD: [Effort; 3] = [Effort::Low, Effort::Medium, Effort::High];

/// The catalogue entry for `id` on `format`; the body is built locally, nothing is sent.
fn entry(id: &str, format: WireFormat) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.to_string(),
        ProviderSettings { base_url: Some("http://127.0.0.1:1".into()), format: Some(format), ..Default::default() },
    )]);
    Registry::from_catalogue(embedded(), &settings).unwrap().provider(id).unwrap().clone()
}

fn request(model: &str, effort: Option<Effort>) -> ChatRequest {
    ChatRequest { model: model.into(), messages: vec![Message::user("hello")], effort, max_output: Some(30_000), ..Default::default() }
}

fn responses(effort: Option<Effort>) -> Value {
    let p = Responses::new(entry("openai", WireFormat::Responses), None).unwrap();
    serde_json::from_str(&p.body(&request("gpt-5", effort)).unwrap()).unwrap()
}

fn chat(id: &str, model: &str, effort: Option<Effort>) -> Value {
    let p = ChatCompletions::new(entry(id, WireFormat::ChatCompletions), None).unwrap();
    serde_json::from_str(&p.body(&request(model, effort)).unwrap()).unwrap()
}

fn messages(model: &str, effort: Option<Effort>) -> Value {
    let p = Messages::new(entry("anthropic", WireFormat::Messages), None).unwrap();
    serde_json::from_str(&p.body(&request(model, effort)).unwrap()).unwrap()
}

fn gemini(effort: Option<Effort>) -> Value {
    let p = Gemini::new(entry("google", WireFormat::Gemini), None).unwrap();
    serde_json::from_str(&p.body(&request("gemini-3.8-flash", effort)).unwrap()).unwrap()
}

#[tokio::test]
async fn effort_none_as_str() {
    assert_eq!(OLD.map(Effort::as_str), ["low", "medium", "high"]);
    assert_eq!(Effort::None.as_str(), "none");
}

#[tokio::test]
async fn responses_none() {
    assert_eq!(responses(Some(Effort::None))["reasoning"]["effort"], "none");
    for effort in OLD {
        assert_eq!(responses(Some(effort))["reasoning"]["effort"], effort.as_str());
    }
}

#[tokio::test]
async fn chat_none() {
    let high = chat("deepseek", "deepseek-v4-pro", Some(Effort::High));
    assert_eq!(high["reasoning_effort"], "high");
    let none = chat("deepseek", "deepseek-v4-pro", Some(Effort::None));
    assert_eq!(none["reasoning_effort"], "none", "none where High carries high");
    // the openrouter rule stays: `reasoning.effort` and no `reasoning_effort`
    let routed = chat("openrouter", "anthropic/claude-sonnet-4.6", Some(Effort::None));
    assert_eq!(routed["reasoning"], json!({"effort": "none"}));
    assert!(routed.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn messages_none_omits_thinking() {
    for model in ["claude-sonnet-4-5", "claude-opus-5-5"] {
        assert!(messages(model, Some(Effort::High)).get("thinking").is_some(), "{model}: High thinks");
        assert!(messages(model, Some(Effort::None)).get("thinking").is_none(), "{model}: None sends no thinking block");
    }
}

#[tokio::test]
async fn gemini_none_budget_zero() {
    assert_eq!(gemini(Some(Effort::High))["generationConfig"]["thinkingConfig"]["thinkingBudget"], 24576);
    assert_eq!(gemini(Some(Effort::None))["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
}

#[tokio::test]
async fn absent_effort_is_unchanged() {
    // no effort: no field of any wire carries one
    assert!(responses(None).get("reasoning").is_none());
    for (id, model) in [("deepseek", "deepseek-v4-pro"), ("openrouter", "anthropic/claude-sonnet-4.6")] {
        let body = chat(id, model, None);
        assert!(body.get("reasoning").is_none() && body.get("reasoning_effort").is_none(), "{id}");
    }
    let body = messages("claude-sonnet-4-5", None);
    assert!(body.get("thinking").is_none() && body.get("output_config").is_none());
    assert!(gemini(None)["generationConfig"].get("thinkingConfig").is_none());
    // the three older levels keep their forms
    for (effort, budget) in OLD.into_iter().zip([2048, 8192, 24576]) {
        assert_eq!(messages("claude-sonnet-4-5", Some(effort))["thinking"], json!({"type": "enabled", "budget_tokens": budget}));
    }
    for (effort, budget) in OLD.into_iter().zip([1024, 8192, 24576]) {
        assert_eq!(gemini(Some(effort))["generationConfig"]["thinkingConfig"]["thinkingBudget"], budget);
    }
    assert_eq!(chat("deepseek", "deepseek-v4-pro", Some(Effort::Low))["reasoning_effort"], "low");
}
