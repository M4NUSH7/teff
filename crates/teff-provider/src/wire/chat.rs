//! OpenAI Chat Completions: request mapping and stream parser.
//!
//! Gateway quirks handled here:
//! - OpenRouter: `cache_control` on content parts for models that cache only at explicit
//!   breakpoints; reasoning effort as `reasoning.effort`; `reasoning_details` kept opaque
//!   and echoed back on the next request.
//! - OpenCode Zen and Go: a stable `x-opencode-session` header per conversation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;
use std::time::SystemTime;

use base64::Engine as _;
use futures_util::future::BoxFuture;
use futures_util::{Stream, StreamExt};
use reqwest::{Client, Method, Request};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::cache::{self, Lifetimes};
use crate::decision_family::ListEntry;
use crate::error::{ProviderError, classify, error_message, parse_reset};
use crate::http::{self, KeyHeader, RetryPolicy};
use crate::keys::Secret;
use crate::provider::{ModelEntry, Provider, ProviderEntry};
use crate::types::{
    CacheBoundary, CacheTtl, ChatRequest, EventStream, Message, Opaque, Part, Role, StopReason,
    StreamEvent, ToolChoice, Usage, WireFormat,
};

/// Anthropic and OpenRouter accept at most four explicit cache breakpoints.
pub const MAX_BREAKPOINTS: usize = 4;

// [SOT:provider:token-param] The output limit parameter selected for a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenParam {
    MaxTokens,
    MaxCompletionTokens,
}

fn default_param(base_url: &str, model_id: &str) -> TokenParam {
    let model = model_id.rsplit('/').next().unwrap_or(model_id).to_ascii_lowercase();
    if base_url.contains("api.openai.com")
        || ["o1", "o3", "o4", "gpt-5"].iter().any(|prefix| model.starts_with(prefix))
    {
        TokenParam::MaxCompletionTokens
    } else {
        TokenParam::MaxTokens
    }
}

fn wants_other(sent: TokenParam, message: &str) -> Option<TokenParam> {
    let message = message.to_ascii_lowercase();
    if !message.contains("max_completion_tokens") {
        return None;
    }
    let (other, needles): (_, &[&str]) = match sent {
        TokenParam::MaxTokens => (
            TokenParam::MaxCompletionTokens,
            &["unsupported", "not supported", "use "],
        ),
        TokenParam::MaxCompletionTokens => (
            TokenParam::MaxTokens,
            &["unsupported", "unrecognized", "unknown parameter"],
        ),
    };
    needles.iter().any(|needle| message.contains(needle)).then_some(other)
}

#[derive(Debug)]
pub struct ChatCompletions {
    entry: ProviderEntry,
    key: Option<Secret>,
    client: Client,
    retry: RetryPolicy,
    learned: Mutex<BTreeMap<String, TokenParam>>,
    /// Used for the session header when a request carries no session id.
    fallback_session: String,
    /// Lifetimes the models refused, and what the user was told about them.
    lifetimes: Lifetimes,
}

impl ChatCompletions {
    pub fn new(entry: ProviderEntry, key: Option<Secret>) -> Result<Self, ProviderError> {
        Ok(Self::with_client(entry, key, http::client()?))
    }

    pub fn with_client(entry: ProviderEntry, key: Option<Secret>, client: Client) -> Self {
        ChatCompletions {
            entry,
            key,
            client,
            retry: RetryPolicy::default(),
            learned: Mutex::new(BTreeMap::new()),
            fallback_session: http::fallback_session(),
            lifetimes: Lifetimes::default(),
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    fn is_openrouter(&self) -> bool {
        self.entry.id == "openrouter" || self.entry.base_url.contains("openrouter.ai")
    }

    /// The JSON body for `req`.
    pub fn body(&self, req: &ChatRequest) -> Result<String, ProviderError> {
        self.body_with(req, self.token_param(req))
    }

    fn token_param(&self, req: &ChatRequest) -> TokenParam {
        let model = self.entry.model_or_default(&req.model);
        self.learned
            .lock()
            .unwrap()
            .get(&model.id)
            .copied()
            .unwrap_or_else(|| default_param(&self.base(&model), &model.id))
    }

    fn body_with(&self, req: &ChatRequest, param: TokenParam) -> Result<String, ProviderError> {
        req.validate_images()?;
        let model = self.entry.model_or_default(&req.model);
        if model.format != WireFormat::ChatCompletions {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "model `{}` uses the {:?} wire format",
                    model.id, model.format
                ),
            });
        }
        let marks = if model.caps.cache_breakpoints {
            Marks::from(req)
        } else {
            Marks::default()
        };
        let mut messages = Vec::new();
        let system = texts(&req.system);
        if !system.is_empty() {
            messages.push(WireMessage::new(
                "system",
                Some(content(
                    system,
                    marks.system.then(|| self.lifetimes.resolve(&model, &self.entry, req.cache_ttl)),
                )),
            ));
        }
        for (i, m) in req.messages.iter().enumerate() {
            messages.extend(map_message(m, marks.messages.contains(&i))?);
        }
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function",
                       "function": {"name": t.name, "description": t.description, "parameters": t.schema}})
            })
            .collect();
        let has_tools = !tools.is_empty();
        let effort = req
            .effort
            .filter(|_| model.caps.reasoning)
            .map(|e| e.as_str());
        let body = Body {
            model: &model.id,
            messages,
            tool_choice: has_tools.then(|| tool_choice(&req.tool_choice)),
            tools,
            parallel_tool_calls: req
                .parallel_tools
                .filter(|_| has_tools && model.caps.parallel_tools),
            max_tokens: req.max_output.filter(|_| param == TokenParam::MaxTokens),
            max_completion_tokens: req.max_output.filter(|_| param == TokenParam::MaxCompletionTokens),
            reasoning_effort: effort.filter(|_| !self.is_openrouter()),
            reasoning: effort
                .filter(|_| self.is_openrouter())
                .map(|e| json!({ "effort": e })),
            stream: true,
            stream_options: json!({"include_usage": true}),
        };
        serde_json::to_string(&body).map_err(|e| ProviderError::Decode {
            detail: e.to_string(),
        })
    }

    /// The HTTP request for a body. The key header is marked sensitive, so `Debug` of the
    /// request never prints it.
    pub fn build_request(&self, req: &ChatRequest, body: &str) -> Result<Request, ProviderError> {
        let model = self.entry.model_or_default(&req.model);
        let url = format!("{}/chat/completions", self.base(&model));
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
        self.entry.base_for(model).trim_end_matches('/').to_string()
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

impl Provider for ChatCompletions {
    fn id(&self) -> &str {
        &self.entry.id
    }

    fn stream<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let model = self.entry.model_or_default(&req.model);
            let mut param = self.token_param(req);
            let mut switched = false;
            let mut resends = 0;
            let resp = loop {
                let body = self.body_with(req, param)?;
                let sent = self.lifetimes.resolve(&model, &self.entry, req.cache_ttl);
                let named = cache::wire_word(sent)
                    .is_some_and(|word| body.contains(&format!(r#""ttl":"{word}""#)));
                let resp = http::send(
                    &self.client,
                    &self.entry.id,
                    || self.build_request(req, &body),
                    self.retry,
                    self.key.as_ref(),
                    classify,
                )
                .await;
                let Err(ProviderError::BadRequest { message }) = &resp else {
                    break resp?;
                };
                if !switched
                    && req.max_output.is_some()
                    && let Some(other) = wants_other(param, message)
                {
                    self.learned.lock().unwrap().insert(model.id.clone(), other);
                    param = other;
                    switched = true;
                } else if named && resends < 2 && message.contains("ttl") {
                    // A 400 naming `ttl` for a lifetime the body names: sent again with the next fit.
                    resends += 1;
                    self.lifetimes.refuse(&model, &self.entry, req.cache_ttl, sent);
                } else {
                    break resp?;
                }
            };
            self.lifetimes.note_fit(&model, &self.entry, req.cache_ttl);
            let reset = parse_reset(resp.headers(), SystemTime::now());
            Ok(events_with_reset(http::sse_data(resp), reset))
        })
    }

    fn take_notices(&self) -> Vec<String> {
        self.lifetimes.take()
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async move { Ok(self.list_entries().await?.into_iter().map(|e| e.id).collect()) })
    }

    fn list_entries(&self) -> BoxFuture<'_, Result<Vec<ListEntry>, ProviderError>> {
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
            let entries = list
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| ProviderError::Decode {
                    detail: "model list has no `data` array".into(),
                })?
                .iter()
                .filter_map(|m| {
                    let text = |field: &str| m.get(field).and_then(Value::as_str).map(String::from);
                    Some(ListEntry { id: text("id")?, kind: text("type"), family: text("family") })
                })
                .collect();
            Ok(entries)
        })
    }
}

// ---- request mapping ----

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Value>,
    stream: bool,
    stream_options: Value,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    content: Option<Content>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_details: Option<Box<RawValue>>,
}

impl WireMessage {
    fn new(role: &'static str, content: Option<Content>) -> Self {
        WireMessage {
            role,
            content,
            tool_calls: None,
            tool_call_id: None,
            reasoning_details: None,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Parts(Vec<TextPart>),
}

#[derive(Serialize)]
struct TextPart {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_url: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<Value>,
}

/// Where `cache_control` goes: positions of the first [`MAX_BREAKPOINTS`] boundaries that
/// map to a content part. `AfterTools` has no content part on this wire; the system
/// breakpoint covers the tool definitions too, since they precede it in the prefix.
#[derive(Default)]
struct Marks {
    system: bool,
    messages: BTreeSet<usize>,
}

impl Marks {
    fn from(req: &ChatRequest) -> Self {
        let mut marks = Marks::default();
        let mut count = 0;
        for boundary in &req.cache {
            if count == MAX_BREAKPOINTS {
                break;
            }
            match *boundary {
                CacheBoundary::AfterSystem if !marks.system && !texts(&req.system).is_empty() => {
                    marks.system = true
                }
                CacheBoundary::AfterMessage(i)
                    if !marks.messages.contains(&i)
                        && req.messages.get(i).is_some_and(has_content) =>
                {
                    marks.messages.insert(i);
                }
                _ => continue,
            }
            count += 1;
        }
        marks
    }
}

fn has_content(m: &Message) -> bool {
    m.parts.iter().any(|p| {
        matches!(p, Part::Text(t) if !t.is_empty()) || matches!(p, Part::ToolResult { .. } | Part::Image(_))
    })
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

fn ephemeral() -> Value {
    ephemeral_for(CacheTtl::FiveMinutes)
}

/// A cache mark; any lifetime but the 5-minute default is named.
fn ephemeral_for(ttl: CacheTtl) -> Value {
    match cache::wire_word(ttl) {
        Some(word) => json!({"type": "ephemeral", "ttl": word}),
        None => json!({"type": "ephemeral"}),
    }
}

fn content(texts: Vec<String>, ttl: Option<CacheTtl>) -> Content {
    if ttl.is_none() && texts.len() == 1 {
        return Content::Text(texts.into_iter().next().unwrap_or_default());
    }
    let last = texts.len().saturating_sub(1);
    Content::Parts(
        texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| TextPart {
                kind: "text",
                text: Some(text),
                image_url: None,
                cache_control: ttl.filter(|_| i == last).map(ephemeral_for),
            })
            .collect(),
    )
}

/// One unified message becomes one or more wire messages; a mark lands on the last one.
fn map_message(m: &Message, mark: bool) -> Result<Vec<WireMessage>, ProviderError> {
    let mut out = Vec::new();
    match m.role {
        Role::User | Role::Tool => {
            for p in &m.parts {
                if let Part::ToolResult {
                    id, content: text, ..
                } = p
                {
                    let mut w = WireMessage::new("tool", Some(Content::Text(text.clone())));
                    w.tool_call_id = Some(id.clone());
                    out.push(w);
                }
            }
            let text = texts(&m.parts);
            if m.parts.iter().any(|p| matches!(p, Part::Image(_))) {
                let parts = m.parts.iter()
                    .filter_map(|p| match p {
                        Part::Text(t) => Some(TextPart {
                            kind: "text", text: Some(t.clone()), image_url: None, cache_control: None,
                        }),
                        Part::Image(image) => Some(TextPart {
                            kind: "image_url",
                            text: None,
                            image_url: Some(json!({"url": format!(
                                "data:{};base64,{}", image.kind.mime(),
                                base64::engine::general_purpose::STANDARD.encode(&image.data)
                            )})),
                            cache_control: None,
                        }),
                        _ => None,
                    })
                    .collect();
                out.push(WireMessage::new("user", Some(Content::Parts(parts))));
            } else if !text.is_empty() {
                out.push(WireMessage::new("user", Some(content(text, None))));
            }
        }
        Role::Assistant => {
            let text = texts(&m.parts);
            let calls: Vec<Value> = m
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolCall { id, name, args } => Some(json!({
                        "id": id, "type": "function",
                        "function": {"name": name, "arguments": args.to_string()}
                    })),
                    _ => None,
                })
                .collect();
            let mut w = WireMessage::new(
                "assistant",
                (!text.is_empty()).then(|| content(text, None)),
            );
            w.tool_calls = (!calls.is_empty()).then_some(calls);
            w.reasoning_details = reasoning_details(&m.parts)?;
            out.push(w);
        }
    }
    if mark && let Some(last) = out.iter_mut().rev().find(|w| w.content.is_some()) {
        last.content = match last.content.take() {
            Some(Content::Text(t)) => Some(content(vec![t], Some(CacheTtl::FiveMinutes))),
            Some(Content::Parts(mut parts)) => {
                if let Some(p) = parts.last_mut() {
                    p.cache_control = Some(ephemeral());
                }
                Some(Content::Parts(parts))
            }
            None => None,
        };
    }
    Ok(out)
}

/// Opaque Chat Completions reasoning, as received. Plain reasoning text is not sent back.
fn reasoning_details(parts: &[Part]) -> Result<Option<Box<RawValue>>, ProviderError> {
    let raws: Vec<&str> = parts
        .iter()
        .filter_map(|p| match p {
            Part::Thinking {
                opaque:
                    Some(Opaque {
                        format: WireFormat::ChatCompletions,
                        raw,
                    }),
                ..
            } => Some(raw.as_str()),
            _ => None,
        })
        .collect();
    let decode = |e: serde_json::Error| ProviderError::Decode {
        detail: format!("reasoning_details: {e}"),
    };
    match raws.as_slice() {
        [] => Ok(None),
        [one] => RawValue::from_string(one.to_string())
            .map(Some)
            .map_err(decode),
        many => {
            let mut items: Vec<Box<RawValue>> = Vec::new();
            for raw in many {
                items.extend(serde_json::from_str::<Vec<Box<RawValue>>>(raw).map_err(decode)?);
            }
            serde_json::value::to_raw_value(&items)
                .map(Some)
                .map_err(decode)
        }
    }
}

fn tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Tool(name) => json!({"type": "function", "function": {"name": name}}),
    }
}

// ---- stream parsing ----

#[derive(Deserialize, Default)]
#[serde(default)]
struct Chunk {
    id: Option<String>,
    model: Option<String>,
    choices: Vec<Choice>,
    usage: Option<WireUsage>,
    error: Option<Value>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Choice {
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    reasoning_details: Option<Vec<Box<RawValue>>>,
    tool_calls: Option<Vec<ToolDelta>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ToolDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    prompt_tokens_details: Option<PromptDetails>,
    completion_tokens_details: Option<CompletionDetails>,
    /// DeepSeek reports cache hits outside `prompt_tokens_details`.
    prompt_cache_hit_tokens: Option<u64>,
    cost: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PromptDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CompletionDetails {
    reasoning_tokens: Option<u64>,
}

/// Applies the usage rule: `prompt_tokens` includes cached tokens on this wire, so they
/// are subtracted from `input`; `completion_tokens` already includes reasoning.
fn normalise(u: &WireUsage) -> Usage {
    let details = u.prompt_tokens_details.as_ref();
    let cache_read = details
        .and_then(|d| d.cached_tokens)
        .or(u.prompt_cache_hit_tokens)
        .unwrap_or(0);
    let written = details.and_then(|d| d.cache_write_tokens);
    let cache_write = written.unwrap_or(0);
    Usage {
        input: u
            .prompt_tokens
            .saturating_sub(cache_read)
            .saturating_sub(cache_write),
        output: u.completion_tokens,
        cache_read,
        cache_write,
        reasoning: u
            .completion_tokens_details
            .as_ref()
            .and_then(|d| d.reasoning_tokens)
            .unwrap_or(0),
        cost_usd: u.cost,
        response_id: None,
        cache_write_known: written.is_some(),
    }
}

struct Call {
    id: String,
    /// Empty until a delta carries the function name; the start event waits for it.
    name: String,
    started: bool,
    /// Argument fragments that arrived before the start event could be sent.
    held: String,
    open: bool,
}

#[derive(Default)]
struct Parser {
    reset: Option<SystemTime>,
    pending: VecDeque<StreamEvent>,
    model: Option<String>,
    response_id: Option<String>,
    stop: Option<StopReason>,
    usage: Option<Usage>,
    calls: BTreeMap<usize, Call>,
    last_call: Option<usize>,
    thinking: String,
    details: Vec<Box<RawValue>>,
}

impl Parser {
    fn feed(&mut self, data: &str) -> Result<(), ProviderError> {
        let chunk: Chunk = serde_json::from_str(data).map_err(|e| ProviderError::Decode {
            detail: format!("stream chunk: {e}"),
        })?;
        if let Some(err) = chunk.error {
            return Err(stream_error(&err, self.reset));
        }
        if self.model.is_none() {
            self.model = chunk.model.filter(|m| !m.is_empty());
        }
        if self.response_id.is_none() {
            self.response_id = chunk.id.filter(|i| !i.is_empty());
        }
        if let Some(u) = &chunk.usage {
            self.usage = Some(normalise(u));
        }
        let Some(choice) = chunk.choices.into_iter().next() else {
            return Ok(());
        };
        if let Some(delta) = choice.delta {
            self.delta(delta);
        }
        if let Some(reason) = choice.finish_reason {
            if reason == "error" {
                return Err(ProviderError::Server { status: 500 });
            }
            self.stop = Some(stop_reason(&reason));
            self.close_calls();
        }
        Ok(())
    }

    fn delta(&mut self, d: Delta) {
        let mut thought = d
            .reasoning_content
            .or(d.reasoning)
            .filter(|t| !t.is_empty());
        if let Some(details) = d.reasoning_details {
            if thought.is_none() {
                let text: String = details
                    .iter()
                    .filter_map(|raw| detail_text(raw.get()))
                    .collect();
                thought = Some(text).filter(|t| !t.is_empty());
            }
            self.details.extend(details);
        }
        if let Some(t) = thought {
            self.thinking.push_str(&t);
            self.pending.push_back(StreamEvent::ThinkingDelta(t));
        }
        if let Some(text) = d.content.filter(|t| !t.is_empty()) {
            self.pending.push_back(StreamEvent::TextDelta(text));
        }
        for call in d.tool_calls.unwrap_or_default() {
            self.tool_delta(call);
        }
    }

    fn tool_delta(&mut self, call: ToolDelta) {
        let index = call
            .index
            .unwrap_or_else(|| match (self.last_call, &call.id) {
                // No index: a new id starts a new call, anything else continues the last one.
                (Some(last), Some(id)) if self.calls.get(&last).is_some_and(|c| &c.id != id) => {
                    last + 1
                }
                (Some(last), _) => last,
                (None, _) => 0,
            });
        self.last_call = Some(index);
        let function = call.function.unwrap_or_default();
        let entry = self.calls.entry(index).or_insert_with(|| Call {
            id: call
                .id
                .clone()
                .filter(|i| !i.is_empty())
                .unwrap_or_else(|| format!("call_{index}")),
            name: String::new(),
            started: false,
            held: String::new(),
            open: true,
        });
        if entry.name.is_empty()
            && let Some(name) = function.name.filter(|n| !n.is_empty())
        {
            entry.name = name;
        }
        if let Some(fragment) = function.arguments.filter(|a| !a.is_empty()) {
            if entry.started || !entry.name.is_empty() {
                Self::start(&mut self.pending, index, entry);
                self.pending
                    .push_back(StreamEvent::ToolCallArgs { index, fragment });
            } else {
                entry.held.push_str(&fragment);
            }
        } else if !entry.name.is_empty() {
            Self::start(&mut self.pending, index, entry);
        }
    }

    /// Emits the start event (once) and any arguments held back while the name was unknown.
    fn start(pending: &mut VecDeque<StreamEvent>, index: usize, call: &mut Call) {
        if call.started {
            return;
        }
        call.started = true;
        pending.push_back(StreamEvent::ToolCallStart {
            index,
            id: call.id.clone(),
            name: call.name.clone(),
        });
        if !call.held.is_empty() {
            pending.push_back(StreamEvent::ToolCallArgs {
                index,
                fragment: std::mem::take(&mut call.held),
            });
        }
    }

    fn close_calls(&mut self) {
        for (index, call) in self.calls.iter_mut().filter(|(_, c)| c.open) {
            call.open = false;
            // A call that never got a name still has to be announced before it ends.
            Self::start(&mut self.pending, *index, call);
            self.pending
                .push_back(StreamEvent::ToolCallEnd { index: *index });
        }
    }

    /// End of stream (`[DONE]` or the connection closing).
    fn finish(&mut self) -> Result<(), ProviderError> {
        let Some(stop) = self.stop.take() else {
            return Err(ProviderError::Network {
                detail: "stream ended before a finish reason".into(),
            });
        };
        self.close_calls();
        let opaque = (!self.details.is_empty())
            .then(|| serde_json::value::to_raw_value(&self.details))
            .transpose()
            .map_err(|e| ProviderError::Decode {
                detail: e.to_string(),
            })?
            .map(|raw| Opaque {
                format: WireFormat::ChatCompletions,
                raw: raw.get().to_string(),
            });
        if opaque.is_some() || !self.thinking.is_empty() {
            let text = Some(std::mem::take(&mut self.thinking)).filter(|t| !t.is_empty());
            self.pending
                .push_back(StreamEvent::Thinking(Part::Thinking { text, opaque }));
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

fn detail_text(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    match v.get("type")?.as_str()? {
        "reasoning.text" => v.get("text")?.as_str().map(String::from),
        "reasoning.summary" => v.get("summary")?.as_str().map(String::from),
        _ => None,
    }
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "stop" | "end_turn" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_string()),
    }
}

/// An error object sent inside the stream after it started.
fn stream_error(err: &Value, reset: Option<SystemTime>) -> ProviderError {
    let code = err.get("code").and_then(Value::as_u64).map(|c| c as u16);
    match code {
        Some(401 | 403) => ProviderError::Auth,
        Some(429) => ProviderError::RateLimited { reset },
        Some(402) => ProviderError::QuotaExhausted { reset: None },
        Some(c) if c >= 500 => ProviderError::Server { status: c },
        _ => ProviderError::BadRequest {
            message: error_message(&json!({ "error": err }).to_string()),
        },
    }
}

/// Turns SSE data payloads into stream events. Stops after the first error.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::OPENCODE_SESSION_HEADER;
    use crate::types::Message;
    use reqwest::header::AUTHORIZATION;

    fn entry(id: &str, base: &str) -> ProviderEntry {
        ProviderEntry {
            id: id.into(),
            name: id.into(),
            base_url: base.into(),
            key_env: vec![],
            format: WireFormat::ChatCompletions,
            local: false,
            headers: Default::default(),
            models: vec![],
        }
    }

    #[test]
    fn request_debug_never_shows_the_key() {
        let adapter = ChatCompletions::with_client(
            entry("openrouter", "https://openrouter.ai/api/v1"),
            Some(Secret::new("sk-test-123")),
            Client::new(),
        );
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            ..Default::default()
        };
        let body = adapter.body(&req).unwrap();
        let request = adapter.build_request(&req, &body).unwrap();
        assert_eq!(
            request.headers()[AUTHORIZATION].to_str().unwrap(),
            "Bearer sk-test-123"
        );
        let printed = format!("{request:?} {adapter:?} {req:?} {body}");
        assert!(!printed.contains("sk-test-123"), "{printed}");
    }

    #[test]
    fn opencode_gets_a_session_header_others_do_not() {
        let req = ChatRequest {
            model: "m".into(),
            session: Some("conv-1".into()),
            ..Default::default()
        };
        let go = ChatCompletions::with_client(
            entry("opencode-go", "https://opencode.ai/inference/go/openai/v1"),
            None,
            Client::new(),
        );
        let r = go.build_request(&req, "{}").unwrap();
        assert_eq!(r.headers()[OPENCODE_SESSION_HEADER], "conv-1");
        let anon = ChatRequest {
            session: None,
            ..req.clone()
        };
        let a = go.build_request(&anon, "{}").unwrap();
        let b = go.build_request(&anon, "{}").unwrap();
        assert_eq!(
            a.headers()[OPENCODE_SESSION_HEADER],
            b.headers()[OPENCODE_SESSION_HEADER]
        );
        let other = ChatCompletions::with_client(
            entry("deepseek", "https://api.deepseek.com"),
            None,
            Client::new(),
        );
        assert!(
            other
                .build_request(&req, "{}")
                .unwrap()
                .headers()
                .get(OPENCODE_SESSION_HEADER)
                .is_none()
        );
    }

    #[test]
    fn usage_rule_subtracts_cache_and_keeps_reasoning_inside_output() {
        let u: WireUsage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"completion_tokens":300,
                "prompt_tokens_details":{"cached_tokens":600,"cache_write_tokens":100},
                "completion_tokens_details":{"reasoning_tokens":120},"cost":0.002}"#,
        )
        .unwrap();
        assert_eq!(
            normalise(&u),
            Usage {
                input: 300,
                output: 300,
                cache_read: 600,
                cache_write: 100,
                reasoning: 120,
                cost_usd: Some(0.002),
                response_id: None,
                cache_write_known: true
            }
        );
        let deepseek: WireUsage = serde_json::from_str(
            r#"{"prompt_tokens":50,"completion_tokens":5,"prompt_cache_hit_tokens":40}"#,
        )
        .unwrap();
        assert_eq!(normalise(&deepseek).input, 10);
        assert_eq!(normalise(&deepseek).cache_read, 40);
    }
}
