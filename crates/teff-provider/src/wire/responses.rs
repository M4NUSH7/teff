//! OpenAI Responses API: request mapping and stream parser.
//!
//! Handles the stateless Responses wire format (`/responses`):
//! - `store: false` on every request.
//! - Encrypted reasoning items from `Opaque` echoed back byte for byte in `input`.
//! - Functions called via `function_call` items, outputs returned via `function_call_output`.
//! - Streaming events parsed into text, reasoning deltas, tool call deltas and usage.
//!
//! CacheBoundary is ignored: OpenAI Responses relies on automatic implicit prompt caching.

use std::collections::{BTreeMap, VecDeque};
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use futures_util::{Stream, StreamExt};
use reqwest::{Client, Method, Request};
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{
    ProviderError, classify, error_message, from_code_name, is_context_error, parse_reset,
};
use crate::http::{self, KeyHeader, RetryPolicy};
use crate::keys::Secret;
use crate::provider::{ModelEntry, Provider, ProviderEntry};
use crate::types::{
    ChatRequest, EventStream, Message, Opaque, Part, Role, StopReason, StreamEvent, ToolChoice,
    Usage, WireFormat,
};

#[derive(Debug)]
pub struct Responses {
    entry: ProviderEntry,
    key: Option<Secret>,
    client: Client,
    retry: RetryPolicy,
    fallback_session: String,
}

impl Responses {
    pub fn new(entry: ProviderEntry, key: Option<Secret>) -> Result<Self, ProviderError> {
        Ok(Self::with_client(entry, key, http::client()?))
    }

    pub fn with_client(entry: ProviderEntry, key: Option<Secret>, client: Client) -> Self {
        Responses {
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
        if model.format != WireFormat::Responses {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "model `{}` uses the {:?} wire format",
                    model.id, model.format
                ),
            });
        }

        // CacheBoundary is ignored: OpenAI Responses relies on automatic implicit prompt caching.
        let _ = &req.cache;

        let system_texts = texts(&req.system);
        let instructions = if system_texts.is_empty() {
            None
        } else {
            Some(system_texts.join("\n\n"))
        };

        let mut input = Vec::new();
        for m in &req.messages {
            input.extend(map_message(m)?);
        }

        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.schema,
                })
            })
            .collect();
        let has_tools = !tools.is_empty();

        let tool_choice = if has_tools {
            Some(map_tool_choice(&req.tool_choice))
        } else {
            None
        };

        let parallel_tool_calls = req
            .parallel_tools
            .filter(|_| has_tools && model.caps.parallel_tools);

        let reasoning = req
            .effort
            .filter(|_| model.caps.reasoning)
            .map(|e| json!({ "effort": e.as_str() }));

        let include = if model.caps.reasoning {
            Some(vec!["reasoning.encrypted_content"])
        } else {
            None
        };

        let body = RequestBody {
            model: &model.id,
            stream: true,
            store: false,
            instructions,
            input,
            tools,
            tool_choice,
            parallel_tool_calls,
            reasoning,
            max_output_tokens: req.max_output,
            include,
        };

        serde_json::to_string(&body).map_err(|e| ProviderError::Decode {
            detail: e.to_string(),
        })
    }

    /// Builds the HTTP request with headers. Key is marked sensitive.
    pub fn build_request(&self, req: &ChatRequest, body: &str) -> Result<Request, ProviderError> {
        let model = self.entry.model_or_default(&req.model);
        let url = format!("{}/responses", self.base(&model));
        http::post_json(
            &self.entry,
            self.key.as_ref(),
            KeyHeader::Bearer,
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
            "https://api.openai.com/v1".to_string()
        } else {
            base.to_string()
        }
    }

    fn get(&self, url: &str) -> Result<Request, ProviderError> {
        http::request(
            &self.entry,
            self.key.as_ref(),
            KeyHeader::Bearer,
            Method::GET,
            url,
        )
    }
}

impl Provider for Responses {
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
                classify,
            )
            .await?;
            let reset = parse_reset(resp.headers(), SystemTime::now());
            Ok(events_with_reset(http::sse_data(resp), reset))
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
                classify,
            )
            .await?;
            let list: Value = resp.json().await.map_err(|e| ProviderError::Decode {
                detail: e.to_string(),
            })?;
            let ids = list
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| ProviderError::Decode {
                    detail: "model list has no `data` array".into(),
                })?
                .iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
                .collect();
            Ok(ids)
        })
    }
}

// ---- Request serialization ----

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
    input: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<Vec<&'static str>>,
}

fn map_tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Tool(name) => json!({
            "type": "function",
            "name": name,
        }),
    }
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

fn map_message(m: &Message) -> Result<Vec<Value>, ProviderError> {
    let mut out = Vec::new();
    match m.role {
        Role::User => {
            if m.parts.iter().any(|p| matches!(p, Part::Image(_))) {
                use base64::Engine as _;
                let mut content = Vec::new();
                for p in &m.parts {
                    match p {
                        Part::Text(text) => content.push(json!({"type": "input_text", "text": text})),
                        Part::Image(image) => content.push(json!({"type": "input_image", "image_url": format!(
                            "data:{};base64,{}", image.kind.mime(), base64::engine::general_purpose::STANDARD.encode(&image.data)
                        )})),
                        Part::ToolResult { id, content: result, .. } => {
                            if !content.is_empty() {
                                out.push(json!({"role": "user", "content": std::mem::take(&mut content)}));
                            }
                            out.push(json!({"type": "function_call_output", "call_id": id, "output": result}));
                        }
                        _ => {}
                    }
                }
                if !content.is_empty() {
                    out.push(json!({"role": "user", "content": content}));
                }
                return Ok(out);
            }
            for p in &m.parts {
                match p {
                    Part::Text(t) => {
                        out.push(json!({
                            "role": "user",
                            "content": t,
                        }));
                    }
                    Part::ToolResult { id, content, .. } => {
                        out.push(json!({
                            "type": "function_call_output",
                            "call_id": id,
                            "output": content,
                        }));
                    }
                    _ => {}
                }
            }
        }
        Role::Tool => {
            for p in &m.parts {
                match p {
                    Part::ToolResult { id, content, .. } => {
                        out.push(json!({
                            "type": "function_call_output",
                            "call_id": id,
                            "output": content,
                        }));
                    }
                    Part::Text(t) => {
                        out.push(json!({
                            "role": "user",
                            "content": t,
                        }));
                    }
                    _ => {}
                }
            }
        }
        Role::Assistant => {
            for p in &m.parts {
                match p {
                    Part::Thinking {
                        opaque:
                            Some(Opaque {
                                format: WireFormat::Responses,
                                raw,
                            }),
                        ..
                    } => {
                        let item: Value =
                            serde_json::from_str(raw).map_err(|e| ProviderError::Decode {
                                detail: format!("invalid opaque reasoning item: {e}"),
                            })?;
                        out.push(item);
                    }
                    Part::Text(t) => {
                        out.push(json!({
                            "role": "assistant",
                            "content": t,
                        }));
                    }
                    Part::ToolCall { id, name, args } => {
                        out.push(json!({
                            "type": "function_call",
                            "call_id": id,
                            "name": name,
                            "arguments": args.to_string(),
                        }));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(out)
}

// ---- Stream parsing ----

struct ToolCallState {
    open: bool,
}

#[derive(Default)]
struct Parser {
    reset: Option<SystemTime>,
    pending: VecDeque<StreamEvent>,
    model: Option<String>,
    stop: Option<StopReason>,
    usage: Option<Usage>,
    thinking_text: String,
    had_opaque_thinking: bool,
    calls: BTreeMap<usize, ToolCallState>,
    last_call_index: Option<usize>,
    item_call_indices: BTreeMap<String, usize>,
}

impl Parser {
    fn feed(&mut self, data: &str) -> Result<(), ProviderError> {
        let v: Value = serde_json::from_str(data).map_err(|e| ProviderError::Decode {
            detail: format!("stream chunk: {e}"),
        })?;

        if let Some(err) = v.get("error") {
            return Err(stream_error(err, self.reset));
        }

        let event_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "error" => {
                return Err(stream_error(&v, self.reset));
            }
            "response.failed" => {
                let err = v.get("response").and_then(|r| r.get("error")).unwrap_or(&v);
                return Err(stream_error(err, self.reset));
            }
            "response.output_text.delta" => {
                if let Some(delta) = v.get("delta").and_then(Value::as_str) {
                    self.pending
                        .push_back(StreamEvent::TextDelta(delta.to_string()));
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = v.get("delta").and_then(Value::as_str) {
                    self.thinking_text.push_str(delta);
                    self.pending
                        .push_back(StreamEvent::ThinkingDelta(delta.to_string()));
                }
            }
            "response.output_item.added" => {
                let output_index = v
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                if let Some(item) = v.get("item") {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let index = output_index
                            .unwrap_or_else(|| self.last_call_index.map_or(0, |l| l + 1));
                        self.last_call_index = Some(index);
                        if !item_id.is_empty() {
                            self.item_call_indices.insert(item_id.to_string(), index);
                        }
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                        self.calls.insert(index, ToolCallState { open: true });
                        self.pending.push_back(StreamEvent::ToolCallStart {
                            index,
                            id: call_id.to_string(),
                            name: name.to_string(),
                        });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let index = self.resolve_tool_index(&v);
                if let Some(delta) = v.get("delta").and_then(Value::as_str) {
                    self.pending.push_back(StreamEvent::ToolCallArgs {
                        index,
                        fragment: delta.to_string(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                let index = self.resolve_tool_index(&v);
                if let Some(call) = self.calls.get_mut(&index)
                    && call.open
                {
                    call.open = false;
                    self.pending.push_back(StreamEvent::ToolCallEnd { index });
                }
            }
            "response.output_item.done" => {
                if let Some(item) = v.get("item") {
                    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                    if kind == "function_call" {
                        let index = self.resolve_tool_index(&v);
                        if let Some(call) = self.calls.get_mut(&index)
                            && call.open
                        {
                            call.open = false;
                            self.pending.push_back(StreamEvent::ToolCallEnd { index });
                        }
                    } else if kind == "reasoning" {
                        // The summary deltas belong to this item; the next one starts empty.
                        let streamed = std::mem::take(&mut self.thinking_text);
                        let text = if !streamed.is_empty() {
                            Some(streamed)
                        } else {
                            extract_summary(item)
                        };
                        let raw =
                            serde_json::to_string(item).map_err(|e| ProviderError::Decode {
                                detail: e.to_string(),
                            })?;
                        self.had_opaque_thinking = true;
                        self.pending
                            .push_back(StreamEvent::Thinking(Part::Thinking {
                                text,
                                opaque: Some(Opaque {
                                    format: WireFormat::Responses,
                                    raw,
                                }),
                            }));
                    }
                }
            }
            "response.completed" => {
                let resp = v.get("response").unwrap_or(&v);
                if self.model.is_none() {
                    self.model = resp.get("model").and_then(Value::as_str).map(String::from);
                }
                if let Some(u) = resp.get("usage") {
                    let mut usage = normalise_usage(u);
                    usage.response_id = resp
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|i| !i.is_empty())
                        .map(String::from);
                    self.usage = Some(usage);
                }
                let status = resp
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                self.stop = Some(stop_reason(status, !self.calls.is_empty()));
                self.close_all_calls();
            }
            "response.incomplete" => {
                let resp = v.get("response").unwrap_or(&v);
                let reason = resp
                    .get("incomplete_details")
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("max_output_tokens");
                self.stop = Some(match reason {
                    "content_filter" => StopReason::ContentFilter,
                    _ => StopReason::MaxTokens,
                });
                self.close_all_calls();
            }
            _ => {}
        }
        Ok(())
    }

    fn resolve_tool_index(&mut self, v: &Value) -> usize {
        if let Some(idx) = v.get("output_index").and_then(Value::as_u64) {
            let idx = idx as usize;
            self.last_call_index = Some(idx);
            return idx;
        }
        if let Some(item_id) = v.get("item_id").and_then(Value::as_str)
            && let Some(&idx) = self.item_call_indices.get(item_id)
        {
            return idx;
        }
        self.last_call_index.unwrap_or(0)
    }

    fn close_all_calls(&mut self) {
        for (index, call) in self.calls.iter_mut().filter(|(_, c)| c.open) {
            call.open = false;
            self.pending
                .push_back(StreamEvent::ToolCallEnd { index: *index });
        }
    }

    fn finish(&mut self) -> Result<(), ProviderError> {
        let Some(stop) = self.stop.take() else {
            return Err(ProviderError::Network {
                detail: "stream ended before a finish reason".into(),
            });
        };
        self.close_all_calls();

        if !self.had_opaque_thinking && !self.thinking_text.is_empty() {
            let text = Some(std::mem::take(&mut self.thinking_text));
            self.pending
                .push_back(StreamEvent::Thinking(Part::Thinking { text, opaque: None }));
        }

        if let Some(u) = self.usage.take() {
            self.pending.push_back(StreamEvent::Usage(u));
        }

        self.pending.push_back(StreamEvent::Done {
            stop,
            model_served: self.model.take(),
        });
        Ok(())
    }
}

fn extract_summary(item: &Value) -> Option<String> {
    item.get("summary")
        .and_then(|s| {
            if let Some(str_val) = s.as_str() {
                Some(str_val.to_string())
            } else if let Some(arr) = s.as_array() {
                let texts: Vec<&str> = arr
                    .iter()
                    .filter_map(|el| el.get("text").and_then(Value::as_str))
                    .collect();
                if texts.is_empty() {
                    None
                } else {
                    Some(texts.join(""))
                }
            } else {
                None
            }
        })
        .filter(|t| !t.is_empty())
}

/// Input excludes cache reads and writes; output includes its reasoning share.
fn normalise_usage(u: &Value) -> Usage {
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // Optional input_tokens_details.cache_write_tokens: https://openrouter.ai/docs/cookbook/administration/usage-accounting
    let written_count = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let written = written_count.unwrap_or(0);
    let reasoning = u
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cost = u
        .get("cost")
        .or_else(|| u.get("cost_usd"))
        .and_then(Value::as_f64);

    Usage {
        input: input_tokens.saturating_sub(cached).saturating_sub(written),
        output: output_tokens,
        cache_read: cached,
        cache_write: written,
        reasoning,
        cost_usd: cost,
        response_id: None,
        cache_write_known: written_count.is_some(),
    }
}

fn stop_reason(status: &str, had_tool_calls: bool) -> StopReason {
    if had_tool_calls {
        return StopReason::ToolUse;
    }
    match status {
        "completed" | "stop" => StopReason::EndTurn,
        "content_filter" => StopReason::ContentFilter,
        "max_output_tokens" | "length" => StopReason::MaxTokens,
        other => StopReason::Other(other.to_string()),
    }
}

fn stream_error(err: &Value, reset: Option<SystemTime>) -> ProviderError {
    if let Some(known) = err
        .get("code")
        .and_then(Value::as_str)
        .and_then(from_code_name)
    {
        return match known {
            ProviderError::RateLimited { .. } => ProviderError::RateLimited { reset },
            other => other,
        };
    }
    let code = err
        .get("code")
        .and_then(Value::as_u64)
        .or_else(|| {
            err.get("code")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
        })
        .map(|c| c as u16);
    let message = error_message(&err.to_string());
    let lower = message.to_ascii_lowercase();

    match code {
        Some(401 | 403) => ProviderError::Auth,
        Some(429) => ProviderError::RateLimited { reset },
        Some(402) => ProviderError::QuotaExhausted { reset: None },
        Some(c) if c >= 500 => ProviderError::Server { status: c },
        Some(400 | 413) if is_context_error(&lower) => ProviderError::ContextTooLong,
        _ => {
            if is_context_error(&lower) {
                ProviderError::ContextTooLong
            } else {
                ProviderError::BadRequest { message }
            }
        }
    }
}

/// Converts SSE data payloads into stream events. Stops after the first error.
pub fn events(
    data: impl Stream<Item = Result<String, ProviderError>> + Send + 'static,
) -> EventStream {
    events_with_reset(data, None)
}

fn events_with_reset(
    data: impl Stream<Item = Result<String, ProviderError>> + Send + 'static,
    reset: Option<SystemTime>,
) -> EventStream {
    let parser = Parser {
        reset,
        ..Default::default()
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
