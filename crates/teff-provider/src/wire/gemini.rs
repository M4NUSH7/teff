//! Google Gemini API: request mapping and stream parser.
//!
//! Handles the stateless Gemini wire format (`/models/{model}:streamGenerateContent?alt=sse`):
//! - Key passed via `x-goog-api-key` header.
//! - System instructions as `systemInstruction`.
//! - Conversation turns as `contents` with roles `user` and `model`.
//! - Function calls generated without IDs: stable IDs (`call_<turn>_<index>`, the turn being
//!   the number of assistant messages before it) assigned and mapped back by name.
//! - Thought signatures: a part that carries one is kept whole as `Opaque` and replaces the
//!   plain part when the model turn is sent back, so every part is echoed once, in place.
//! - Usage mapped from `usageMetadata` (`cachedContentTokenCount`, `promptTokenCount`, etc.).
//! - Distinct finish reasons: `SAFETY` -> `StopReason::Safety`, `RECITATION` -> `StopReason::Recitation`.
//! - Errors: `INVALID_ARGUMENT` token limits -> `ContextTooLong`, `RESOURCE_EXHAUSTED` -> `RateLimited` with `retryDelay`.
//!
//! CacheBoundary is ignored: Gemini relies on automatic implicit caching; explicit cachedContents resources are out of scope.

use std::collections::{BTreeMap, VecDeque};
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use futures_util::{Stream, StreamExt};
use reqwest::{Client, Method, Request, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{ProviderError, classify_gemini};
use crate::http::{self, KeyHeader, RetryPolicy};
use crate::keys::Secret;
use crate::provider::{ModelEntry, Provider, ProviderEntry};
use crate::types::{
    ChatRequest, EventStream, Message, Opaque, Part, Role, StopReason, StreamEvent, ToolChoice,
    Usage, WireFormat,
};

pub const GEMINI_KEY_HEADER: &str = "x-goog-api-key";

#[derive(Debug)]
pub struct Gemini {
    entry: ProviderEntry,
    key: Option<Secret>,
    client: Client,
    retry: RetryPolicy,
    fallback_session: String,
}

impl Gemini {
    pub fn new(entry: ProviderEntry, key: Option<Secret>) -> Result<Self, ProviderError> {
        Ok(Self::with_client(entry, key, http::client()?))
    }

    pub fn with_client(entry: ProviderEntry, key: Option<Secret>, client: Client) -> Self {
        Gemini {
            entry,
            key,
            client,
            retry: RetryPolicy::default(),
            fallback_session: http::fallback_session(),
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Generates the JSON request body for `req`.
    pub fn body(&self, req: &ChatRequest) -> Result<String, ProviderError> {
        req.validate_images()?;
        let model = self.entry.model_or_default(&req.model);
        if model.format != WireFormat::Gemini {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "model `{}` uses the {:?} wire format",
                    model.id, model.format
                ),
            });
        }

        // CacheBoundary is ignored: Gemini relies on automatic implicit caching; explicit cachedContents resources are out of scope.
        let _ = &req.cache;

        let system_texts = texts(&req.system);
        let system_instruction = if system_texts.is_empty() {
            None
        } else {
            Some(json!({
                "parts": system_texts.into_iter().map(|t| json!({"text": t})).collect::<Vec<_>>()
            }))
        };

        // Track tool call IDs from assistant turns so we can map tool results back by function name and order
        let mut call_id_to_name: BTreeMap<String, String> = BTreeMap::new();
        for m in &req.messages {
            if m.role == Role::Assistant {
                for p in &m.parts {
                    if let Part::ToolCall { id, name, .. } = p {
                        call_id_to_name.insert(id.clone(), name.clone());
                    }
                }
            }
        }

        let mut contents = Vec::new();
        for m in &req.messages {
            contents.extend(map_message(m, &call_id_to_name)?);
        }

        let tools = if req.tools.is_empty() {
            None
        } else {
            let decls: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.schema,
                    })
                })
                .collect();
            Some(vec![json!({ "functionDeclarations": decls })])
        };

        let tool_config = if req.tools.is_empty() {
            None
        } else {
            let fc_config = match &req.tool_choice {
                ToolChoice::Auto => json!({ "mode": "AUTO" }),
                ToolChoice::None => json!({ "mode": "NONE" }),
                ToolChoice::Required => json!({ "mode": "ANY" }),
                ToolChoice::Tool(name) => json!({
                    "mode": "ANY",
                    "allowedFunctionNames": [name]
                }),
            };
            Some(json!({ "functionCallingConfig": fc_config }))
        };

        let mut gen_config = json!({});
        if let Some(max) = req.max_output {
            gen_config["maxOutputTokens"] = json!(max);
        }
        if let Some(effort) = req.effort.filter(|_| model.caps.reasoning) {
            let budget = match effort {
                crate::types::Effort::Low => 1024,
                crate::types::Effort::Medium => 8192,
                crate::types::Effort::High => 24576,
                crate::types::Effort::None => unimplemented!("46-04a: gemini budget for none"),
            };
            gen_config["thinkingConfig"] = json!({
                "includeThoughts": true,
                "thinkingBudget": budget,
            });
        }
        let generation_config = if gen_config.as_object().is_some_and(|o| !o.is_empty()) {
            Some(gen_config)
        } else {
            None
        };

        let body = RequestBody {
            contents,
            system_instruction,
            tools,
            tool_config,
            generation_config,
        };

        serde_json::to_string(&body).map_err(|e| ProviderError::Decode {
            detail: e.to_string(),
        })
    }

    /// Builds the HTTP request. The API key is placed in `x-goog-api-key` and marked sensitive.
    pub fn build_request(&self, req: &ChatRequest, body: &str) -> Result<Request, ProviderError> {
        let model = self.entry.model_or_default(&req.model);
        let model_path = if model.id.starts_with("models/") {
            model.id.clone()
        } else {
            format!("models/{}", model.id)
        };
        let url = format!(
            "{}/{}:streamGenerateContent?alt=sse",
            self.base(&model),
            model_path
        );
        http::post_json(
            &self.entry,
            self.key.as_ref(),
            KeyHeader::Named(GEMINI_KEY_HEADER),
            &url,
            body,
            req.session.as_deref(),
            &self.fallback_session,
            &[],
        )
    }

    fn base(&self, model: &ModelEntry) -> String {
        let base = self.entry.base_for(model).trim_end_matches('/');
        if base.is_empty() {
            "https://generativelanguage.googleapis.com/v1beta".to_string()
        } else {
            base.to_string()
        }
    }

    fn get(&self, url: &str) -> Result<Request, ProviderError> {
        http::request(
            &self.entry,
            self.key.as_ref(),
            KeyHeader::Named(GEMINI_KEY_HEADER),
            Method::GET,
            url,
        )
    }
}

impl Provider for Gemini {
    fn id(&self) -> &str {
        &self.entry.id
    }

    fn stream<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let body = self.body(req)?;
            let resp = http::send(
                &self.client,
                &self.entry.id,
                || self.build_request(req, &body),
                self.retry,
                self.key.as_ref(),
                classify_gemini,
            )
            .await?;
            // Call ids carry the turn number, so results map back to the right function
            // name across turns.
            let turn = req
                .messages
                .iter()
                .filter(|m| m.role == Role::Assistant)
                .count();
            Ok(events_for_turn(http::sse_data(resp), turn))
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async move {
            let url = format!("{}/models", self.entry.base_url.trim_end_matches('/'));
            let resp = http::send(
                &self.client,
                &self.entry.id,
                || self.get(&url),
                self.retry,
                self.key.as_ref(),
                classify_gemini,
            )
            .await?;
            let list: Value = resp.json().await.map_err(|e| ProviderError::Decode {
                detail: e.to_string(),
            })?;
            let models = list
                .get("models")
                .and_then(Value::as_array)
                .ok_or_else(|| ProviderError::Decode {
                    detail: "model list has no `models` array".into(),
                })?
                .iter()
                .filter_map(|m| {
                    m.get("name")
                        .and_then(Value::as_str)
                        .map(|n| n.strip_prefix("models/").unwrap_or(n).to_string())
                })
                .collect();
            Ok(models)
        })
    }
}

// ---- Request serialization ----

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RequestBody {
    contents: Vec<WireContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<Value>,
}

#[derive(Serialize)]
struct WireContent {
    role: &'static str,
    parts: Vec<Value>,
}

fn texts(parts: &[Part]) -> Vec<String> {
    parts
        .iter()
        .filter_map(|p| {
            if let Part::Text(t) = p {
                Some(t.clone())
            } else {
                None
            }
        })
        .collect()
}

fn map_message(
    m: &Message,
    call_id_to_name: &BTreeMap<String, String>,
) -> Result<Vec<WireContent>, ProviderError> {
    let mut out = Vec::new();
    match m.role {
        Role::User => {
            let mut parts = Vec::new();
            for p in &m.parts {
                match p {
                    Part::Image(image) => {
                        use base64::Engine as _;
                        parts.push(json!({"inlineData": {
                            "mimeType": image.kind.mime(),
                            "data": base64::engine::general_purpose::STANDARD.encode(&image.data),
                        }}));
                    }
                    Part::Text(t) => {
                        parts.push(json!({ "text": t }));
                    }
                    Part::ToolResult { id, content, .. } => {
                        let name = call_id_to_name
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| id.clone());
                        let response_obj = if let Ok(parsed @ Value::Object(_)) =
                            serde_json::from_str::<Value>(content)
                        {
                            parsed
                        } else {
                            json!({ "output": content })
                        };
                        parts.push(json!({
                            "functionResponse": {
                                "name": name,
                                "response": response_obj,
                            }
                        }));
                    }
                    _ => {}
                }
            }
            if !parts.is_empty() {
                out.push(WireContent {
                    role: "user",
                    parts,
                });
            }
        }
        Role::Tool => {
            let mut parts = Vec::new();
            for p in &m.parts {
                match p {
                    Part::ToolResult { id, content, .. } => {
                        let name = call_id_to_name
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| id.clone());
                        let response_obj = if let Ok(parsed @ Value::Object(_)) =
                            serde_json::from_str::<Value>(content)
                        {
                            parsed
                        } else {
                            json!({ "output": content })
                        };
                        parts.push(json!({
                            "functionResponse": {
                                "name": name,
                                "response": response_obj,
                            }
                        }));
                    }
                    Part::Text(t) => {
                        parts.push(json!({ "text": t }));
                    }
                    _ => {}
                }
            }
            if !parts.is_empty() {
                out.push(WireContent {
                    role: "user",
                    parts,
                });
            }
        }
        Role::Assistant => {
            let parts = model_parts(&m.parts)?;
            if !parts.is_empty() {
                out.push(WireContent {
                    role: "model",
                    parts,
                });
            }
        }
    }
    Ok(out)
}

/// The parts of a model turn as Gemini wants them back. A part that carried a
/// `thoughtSignature` is kept whole as an opaque; it replaces the plain text or function
/// call it was split off from, so no part is sent twice. Thought parts and signature-only
/// parts come first (as they arrived), then the text, then the calls.
fn model_parts(parts: &[Part]) -> Result<Vec<Value>, ProviderError> {
    let mut leading: Vec<Value> = Vec::new();
    let mut signed_text: Vec<(String, Value)> = Vec::new();
    let mut signed_calls: Vec<(String, Value, Value, bool)> = Vec::new();
    for p in parts {
        let Part::Thinking {
            opaque:
                Some(Opaque {
                    format: WireFormat::Gemini,
                    raw,
                }),
            ..
        } = p
        else {
            continue;
        };
        let part: Value = serde_json::from_str(raw).map_err(|e| ProviderError::Decode {
            detail: format!("invalid opaque gemini part: {e}"),
        })?;
        let thought = part.get("thought").and_then(Value::as_bool) == Some(true);
        let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
        if let Some(call) = part.get("functionCall") {
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
            let args = call.get("args").cloned().unwrap_or(Value::Null);
            signed_calls.push((name.to_string(), args, part, false));
        } else if !thought && !text.is_empty() {
            signed_text.push((text.to_string(), part));
        } else {
            leading.push(part);
        }
    }

    let mut out = leading;
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    if signed_text.is_empty() {
        out.extend(texts.iter().map(|t| json!({ "text": t })));
    } else {
        let all = texts.concat();
        let mut cursor = 0;
        for (text, part) in signed_text {
            if let Some(at) = all[cursor..].find(&text) {
                if at > 0 {
                    out.push(json!({ "text": &all[cursor..cursor + at] }));
                }
                cursor += at + text.len();
            }
            out.push(part);
        }
        if cursor < all.len() {
            out.push(json!({ "text": &all[cursor..] }));
        }
    }

    for p in parts {
        let Part::ToolCall { name, args, .. } = p else {
            continue;
        };
        let signed = signed_calls
            .iter_mut()
            .find(|(n, a, _, used)| !*used && n == name && a == args);
        match signed {
            Some((_, _, part, used)) => {
                *used = true;
                out.push(part.clone());
            }
            None => out.push(json!({ "functionCall": { "name": name, "args": args } })),
        }
    }
    Ok(out)
}

// ---- Stream parsing ----

#[derive(Default)]
struct Parser {
    pending: VecDeque<StreamEvent>,
    model: Option<String>,
    response_id: Option<String>,
    stop: Option<StopReason>,
    usage: Option<Usage>,
    had_tool_calls: bool,
    tool_call_index: usize,
    /// Number of assistant messages before this one; part of every call id.
    turn: usize,
}

impl Parser {
    fn feed(&mut self, data: &str) -> Result<(), ProviderError> {
        let chunk: Value = serde_json::from_str(data).map_err(|e| ProviderError::Decode {
            detail: format!("stream chunk: {e}"),
        })?;

        if let Some(err) = chunk.get("error") {
            let status = err
                .get("code")
                .and_then(Value::as_u64)
                .map_or(StatusCode::BAD_REQUEST, |c| {
                    StatusCode::from_u16(c as u16).unwrap_or(StatusCode::BAD_REQUEST)
                });
            return Err(classify_gemini(
                status,
                &reqwest::header::HeaderMap::new(),
                &chunk.to_string(),
                SystemTime::now(),
            ));
        }

        if self.model.is_none() {
            self.model = chunk
                .get("modelVersion")
                .and_then(Value::as_str)
                .map(String::from);
        }

        if self.response_id.is_none() {
            self.response_id = chunk
                .get("responseId")
                .and_then(Value::as_str)
                .filter(|i| !i.is_empty())
                .map(String::from);
        }

        if let Some(u) = chunk.get("usageMetadata") {
            let prompt_tokens = u
                .get("promptTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let candidates_tokens = u
                .get("candidatesTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cached_tokens = u
                .get("cachedContentTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let thoughts_tokens = u
                .get("thoughtsTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);

            self.usage = Some(Usage {
                input: prompt_tokens.saturating_sub(cached_tokens),
                output: candidates_tokens.saturating_add(thoughts_tokens),
                cache_read: cached_tokens,
                cache_write: 0,
                reasoning: thoughts_tokens,
                cost_usd: None,
                response_id: None,
                cache_write_known: false,
            });
        }

        if let Some(candidates) = chunk.get("candidates").and_then(Value::as_array) {
            for candidate in candidates {
                if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                    let stop = match reason {
                        "STOP" => StopReason::EndTurn,
                        "MAX_TOKENS" => StopReason::MaxTokens,
                        "SAFETY" => StopReason::Safety,
                        "RECITATION" => StopReason::Recitation,
                        other => StopReason::Other(other.to_string()),
                    };
                    self.stop = Some(stop);
                }

                if let Some(parts) = candidate
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        self.part(part)?;
                    }
                }
            }
        }

        Ok(())
    }

    /// One streamed part. A part with a `thoughtSignature` also becomes an opaque thinking
    /// part holding it whole (see [`model_parts`]); its text or call is still emitted so the
    /// loop and the user see it.
    fn part(&mut self, part: &Value) -> Result<(), ProviderError> {
        let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
        let text = part.get("text").and_then(Value::as_str);
        let signed = part.get("thoughtSignature").is_some();
        let opaque = |part: &Value| -> Result<Opaque, ProviderError> {
            Ok(Opaque {
                format: WireFormat::Gemini,
                raw: serde_json::to_string(part).map_err(|e| ProviderError::Decode {
                    detail: e.to_string(),
                })?,
            })
        };

        if let Some(call) = part.get("functionCall") {
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
            let args = call.get("args").unwrap_or(&Value::Null);
            let index = self.tool_call_index;
            self.tool_call_index += 1;
            self.had_tool_calls = true;
            if signed {
                self.pending
                    .push_back(StreamEvent::Thinking(Part::Thinking {
                        text: None,
                        opaque: Some(opaque(part)?),
                    }));
            }
            self.pending.push_back(StreamEvent::ToolCallStart {
                index,
                id: format!("call_{}_{index}", self.turn),
                name: name.to_string(),
            });
            self.pending.push_back(StreamEvent::ToolCallArgs {
                index,
                fragment: serde_json::to_string(args).map_err(|e| ProviderError::Decode {
                    detail: e.to_string(),
                })?,
            });
            self.pending.push_back(StreamEvent::ToolCallEnd { index });
            return Ok(());
        }

        if is_thought && let Some(text) = text.filter(|t| !t.is_empty()) {
            self.pending
                .push_back(StreamEvent::ThinkingDelta(text.to_string()));
        }
        if signed {
            self.pending
                .push_back(StreamEvent::Thinking(Part::Thinking {
                    text: if is_thought {
                        text.map(String::from)
                    } else {
                        None
                    },
                    opaque: Some(opaque(part)?),
                }));
        }
        if !is_thought && let Some(text) = text.filter(|t| !t.is_empty()) {
            self.pending
                .push_back(StreamEvent::TextDelta(text.to_string()));
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), ProviderError> {
        let Some(mut stop) = self.stop.take() else {
            return Err(ProviderError::Network {
                detail: "stream ended before a finish reason".into(),
            });
        };

        if self.had_tool_calls && stop == StopReason::EndTurn {
            stop = StopReason::ToolUse;
        }

        if let Some(mut u) = self.usage.take() {
            u.response_id = self.response_id.take();
            self.pending.push_back(StreamEvent::Usage(u));
        }

        self.pending.push_back(StreamEvent::Done {
            stop,
            model_served: self.model.take(),
        });
        Ok(())
    }
}

/// Converts SSE data payloads into stream events, as the first assistant turn.
pub fn events(
    data: impl Stream<Item = Result<String, ProviderError>> + Send + 'static,
) -> EventStream {
    events_for_turn(data, 0)
}

/// Converts SSE data payloads into stream events. Stops after the first error. `turn` is
/// the number of assistant messages before this one, so call ids stay unique across turns.
pub fn events_for_turn(
    data: impl Stream<Item = Result<String, ProviderError>> + Send + 'static,
    turn: usize,
) -> EventStream {
    let parser = Parser {
        turn,
        ..Parser::default()
    };
    let state = (Box::pin(data), parser, false);
    Box::pin(futures_util::stream::unfold(
        state,
        |(mut src, mut parser, mut ended)| async move {
            loop {
                if let Some(event) = parser.pending.pop_front() {
                    return Some((Ok(event), (src, parser, ended)));
                }
                if ended {
                    return None;
                }
                let step = match src.next().await {
                    Some(Ok(data)) if data.trim() == "[DONE]" => {
                        ended = true;
                        parser.finish()
                    }
                    Some(Ok(data)) if data.trim().is_empty() => Ok(()),
                    Some(Ok(data)) => parser.feed(&data),
                    Some(Err(e)) => Err(e),
                    None => {
                        ended = true;
                        parser.finish()
                    }
                };
                if let Err(e) = step {
                    parser.pending.clear();
                    return Some((Err(e), (src, parser, true)));
                }
            }
        },
    ))
}
