//! Anthropic Messages wire format adapter.
//!
//! Implements the Anthropic Messages wire format behind the [`Provider`] trait:
//! - Pure request-mapping function (`body`)
//! - Explicit prompt cache breakpoints (`cache_control: {type: "ephemeral"}`)
//!   placed on tools, system, or message content blocks (at most 4; keeping the last 4)
//! - Thinking by model: models up to Claude 4.5 take `thinking: {type: enabled, budget_tokens}`
//!   (low 2,048, medium 8,192, high 24,576, clamped below `max_tokens`); Claude 4.6 and later
//!   take adaptive thinking with `output_config.effort` (4.7 and later reject `budget_tokens`
//!   with a 400). Thinking blocks of every assistant turn go back unchanged, signature
//!   included, in their original position, so the cached prefix stays stable.
//! - Redacted thinking preservation as opaque payload
//! - Stream parser over SSE events
//! - Usage normalisation combining `message_start` and `message_delta`
//! - Errors and rate-limit resets go through `error::classify` / `error::parse_reset`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use futures_util::{Stream, StreamExt};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Client, Method, Request};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::cache::{self, Lifetimes};
use crate::error::{ProviderError, classify, is_context_error};
use crate::http::{self, KeyHeader, RetryPolicy};
use crate::keys::Secret;
use crate::provider::{ModelEntry, Provider, ProviderEntry};
use crate::types::{
    CacheBoundary, CacheTtl, ChatRequest, Effort, EventStream, Message, Opaque, Part, Role,
    StopReason, StreamEvent, ToolChoice, Usage, WireFormat,
};

/// The Anthropic API version required on every request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Anthropic accepts at most four explicit cache breakpoints.
pub const MAX_BREAKPOINTS: usize = 4;

/// A thinking budget below this is rejected by the API.
const MIN_BUDGET: u32 = 1024;

/// Room kept for the answer when a thinking budget is clamped below `max_tokens`.
const MIN_ANSWER: u32 = 1024;

#[derive(Debug)]
pub struct Messages {
    entry: ProviderEntry,
    key: Option<Secret>,
    client: Client,
    retry: RetryPolicy,
    /// Fallback session id used when a request carries no session id.
    fallback_session: String,
    /// Things the adapter changed on the way out (dropped breakpoints, a downgraded tool
    /// choice), one per kind and model. Also written to stderr the first time.
    notices: Mutex<BTreeMap<String, String>>,
    /// Lifetimes the models refused, and what the user was told about them.
    lifetimes: Lifetimes,
}

impl Messages {
    pub fn new(entry: ProviderEntry, key: Option<Secret>) -> Result<Self, ProviderError> {
        Ok(Self::with_client(entry, key, http::client()?))
    }

    pub fn with_client(entry: ProviderEntry, key: Option<Secret>, client: Client) -> Self {
        Messages {
            entry,
            key,
            client,
            retry: RetryPolicy::default(),
            fallback_session: http::fallback_session(),
            notices: Mutex::new(BTreeMap::new()),
            lifetimes: Lifetimes::default(),
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// The notices recorded so far, one line per kind and model.
    pub fn notices(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .notices
            .lock()
            .map(|n| n.values().cloned().collect())
            .unwrap_or_default();
        all.extend(self.lifetimes.said());
        all
    }

    /// Records `text` under `kind` for `model`; only the first of each is logged.
    fn notice(&self, kind: &str, model: &str, text: String) {
        let Ok(mut notices) = self.notices.lock() else {
            return;
        };
        if let std::collections::btree_map::Entry::Vacant(slot) =
            notices.entry(format!("{kind}:{model}"))
        {
            eprintln!("teff: {text}");
            slot.insert(text);
        }
    }

    fn base(&self, model: &ModelEntry) -> String {
        self.entry.base_for(model).trim_end_matches('/').to_string()
    }

    /// The JSON body for `req`.
    pub fn body(&self, req: &ChatRequest) -> Result<String, ProviderError> {
        req.validate_images()?;
        let model = self.entry.model_or_default(&req.model);
        if model.format != WireFormat::Messages {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "model `{}` uses the {:?} wire format",
                    model.id, model.format
                ),
            });
        }

        let (mut marks, dropped) = Marks::from(req);
        // The lifetime the provider takes, and never one this model refused.
        marks.ttl = self.lifetimes.resolve(&model, &self.entry, req.cache_ttl);
        if dropped > 0 {
            self.notice(
                "cache-boundaries",
                &model.id,
                format!(
                    "{}: more than {MAX_BREAKPOINTS} cache boundaries; dropped the earliest {dropped}",
                    model.id
                ),
            );
        }

        // System blocks
        let system_texts = texts(&req.system);
        let system: Option<Vec<SystemBlock>> = if system_texts.is_empty() {
            None
        } else {
            let last_idx = system_texts.len().saturating_sub(1);
            Some(
                system_texts
                    .into_iter()
                    .enumerate()
                    .map(|(i, text)| SystemBlock {
                        kind: "text",
                        text,
                        cache_control: (marks.system && i == last_idx).then(|| ephemeral(marks.ttl)),
                    })
                    .collect(),
            )
        };

        // Tools
        let tools: Option<Vec<ToolWire>> = if req.tools.is_empty() {
            None
        } else {
            let last_idx = req.tools.len().saturating_sub(1);
            Some(
                req.tools
                    .iter()
                    .enumerate()
                    .map(|(i, t)| ToolWire {
                        name: &t.name,
                        description: &t.description,
                        input_schema: &t.schema,
                        cache_control: (marks.tools && i == last_idx).then(|| ephemeral(marks.ttl)),
                    })
                    .collect(),
            )
        };

        // Output cap: `max_output` is the total, thinking included, and never above the
        // catalogue's maximum for the model.
        let cap = (model.max_output > 0).then(|| model.max_output.min(u32::MAX as u64) as u32);
        let max_tokens = req
            .max_output
            .or(cap)
            .unwrap_or(4096)
            .min(cap.unwrap_or(u32::MAX));

        // Thinking: adaptive plus `output_config.effort` where the model rejects
        // `budget_tokens`, a clamped budget where it takes one.
        let effort = req.effort.filter(|_| model.caps.reasoning);
        let (thinking, output_config) = match effort {
            None | Some(Effort::None) => (None, None),
            Some(e) if takes_adaptive(&model.id) => (
                Some(json!({"type": "adaptive", "display": "summarized"})),
                Some(json!({"effort": e.as_str()})),
            ),
            Some(e) => {
                let wanted = match e {
                    Effort::Low => 2048,
                    Effort::Medium => 8192,
                    Effort::High => 24576,
                    Effort::None => 0,
                };
                let budget = wanted.min(max_tokens.saturating_sub(MIN_ANSWER));
                let thinking = (budget >= MIN_BUDGET)
                    .then(|| json!({"type": "enabled", "budget_tokens": budget}));
                (thinking, None)
            }
        };

        // Tool choice: forcing a tool is rejected while thinking is on, which includes the
        // models that think by default; fall back to `auto` there.
        let thinking_on = thinking.is_some() || thinks_by_default(&model.id);
        let tool_choice = if req.tools.is_empty() {
            None
        } else {
            let forced = matches!(req.tool_choice, ToolChoice::Required | ToolChoice::Tool(_));
            let auto = ToolChoice::Auto;
            let choice = if forced && thinking_on {
                self.notice(
                    "tool-choice",
                    &model.id,
                    format!(
                        "{}: a forced tool choice is rejected while thinking is on; using auto",
                        model.id
                    ),
                );
                &auto
            } else {
                &req.tool_choice
            };
            Some(map_tool_choice(choice, req.parallel_tools == Some(false)))
        };

        // Messages
        let messages = map_messages(req, &marks)?;

        let body = Body {
            model: &model.id,
            messages,
            system,
            tools,
            tool_choice,
            thinking,
            output_config,
            max_tokens,
            stream: true,
        };

        serde_json::to_string(&body).map_err(|e| ProviderError::Decode {
            detail: e.to_string(),
        })
    }

    /// Builds the HTTP request for `req` and `body`.
    pub fn build_request(&self, req: &ChatRequest, body: &str) -> Result<Request, ProviderError> {
        let model = self.entry.model_or_default(&req.model);
        let url = format!("{}/messages", self.base(&model));
        http::post_json(
            &self.entry,
            self.key.as_ref(),
            KeyHeader::Named("x-api-key"),
            &url,
            body,
            req.session.as_deref(),
            &self.fallback_session,
            &[("anthropic-version", ANTHROPIC_VERSION)],
        )
    }

    fn get(&self, url: &str) -> Result<Request, ProviderError> {
        let mut request = http::request(
            &self.entry,
            self.key.as_ref(),
            KeyHeader::Named("x-api-key"),
            Method::GET,
            url,
        )?;
        request.headers_mut().insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        Ok(request)
    }
}

impl Provider for Messages {
    fn id(&self) -> &str {
        &self.entry.id
    }

    fn stream<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let send = |body: String| async move {
                http::send(
                    &self.client,
                    &self.entry.id,
                    || self.build_request(req, &body),
                    self.retry,
                    self.key.as_ref(),
                    classify,
                )
                .await
            };
            let model = self.entry.model_or_default(&req.model);
            let mut resends = 0;
            let resp = loop {
                let body = self.body(req)?;
                let sent = self.lifetimes.resolve(&model, &self.entry, req.cache_ttl);
                let named = cache::wire_word(sent)
                    .is_some_and(|word| body.contains(&format!(r#""ttl":"{word}""#)));
                match send(body).await {
                    // A 400 naming `ttl` for a lifetime the body names: sent again with the next fit, twice at most.
                    Err(ProviderError::BadRequest { message })
                        if named && resends < 2 && message.contains("ttl") =>
                    {
                        resends += 1;
                        self.lifetimes.refuse(&model, &self.entry, req.cache_ttl, sent);
                    }
                    other => break other?,
                }
            };
            self.lifetimes.note_fit(&model, &self.entry, req.cache_ttl);
            Ok(events(http::sse_data(resp)))
        })
    }

    fn take_notices(&self) -> Vec<String> {
        self.lifetimes.take()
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

// ---- Model families ----

/// `(major, minor)` of a Claude model id such as `claude-opus-4-7`, `claude-sonnet-4.6` or
/// `claude-3-7-sonnet-20250219`; date stamps are not part of the version.
fn claude_version(id: &str) -> Option<(u32, u32)> {
    let rest = &id[id.find("claude")?..];
    let numbers: Vec<u32> = rest
        .split(['-', '.', '/', '@', ':'])
        .filter(|t| !t.is_empty() && t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|t| t.parse().ok())
        .collect();
    match numbers.as_slice() {
        [] => None,
        [major] => Some((*major, 0)),
        [major, minor, ..] => Some((*major, *minor)),
    }
}

fn is_new_family(id: &str) -> bool {
    id.contains("fable") || id.contains("mythos")
}

/// Claude 4.6 and later (and the Fable and Mythos families) take adaptive thinking with
/// `output_config.effort`; 4.7 and later reject `budget_tokens` with a 400. Older models,
/// and ids this does not recognise, keep the budget form.
fn takes_adaptive(id: &str) -> bool {
    is_new_family(id) || claude_version(id).is_some_and(|v| v >= (4, 6))
}

/// Claude 5 and later think without being asked, so a forced tool choice is rejected there
/// even when the request sets no effort.
fn thinks_by_default(id: &str) -> bool {
    is_new_family(id) || claude_version(id).is_some_and(|v| v >= (5, 0))
}

// ---- Request serialization types ----

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<Vec<SystemBlock>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<ToolWire<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Value>,
    max_tokens: u32,
    stream: bool,
}

#[derive(Serialize)]
struct SystemBlock {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<Value>,
}

#[derive(Serialize)]
struct ToolWire<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<Value>,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    content: Vec<WireContentBlock>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum WireContentBlock {
    Text {
        #[serde(rename = "type")]
        kind: &'static str,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<Value>,
    },
    ToolUse {
        #[serde(rename = "type")]
        kind: &'static str,
        id: String,
        name: String,
        input: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<Value>,
    },
    ToolResult {
        #[serde(rename = "type")]
        kind: &'static str,
        tool_use_id: String,
        content: String,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<Value>,
    },
    Raw(Box<RawValue>),
}

impl WireContentBlock {
    fn set_cache_control(&mut self, mark: Value) {
        match self {
            WireContentBlock::Text { cache_control, .. } => *cache_control = Some(mark),
            WireContentBlock::ToolUse { cache_control, .. } => *cache_control = Some(mark),
            WireContentBlock::ToolResult { cache_control, .. } => *cache_control = Some(mark),
            WireContentBlock::Raw(raw) => {
                if let Ok(mut val) = serde_json::from_str::<Value>(raw.get())
                    && let Some(obj) = val.as_object_mut()
                {
                    obj.insert("cache_control".to_string(), mark);
                    if let Ok(new_raw) = RawValue::from_string(val.to_string()) {
                        *raw = new_raw;
                    }
                }
            }
        }
    }
}

// ---- Cache boundary placement ----

#[derive(Default, Debug, Clone)]
struct Marks {
    tools: bool,
    system: bool,
    messages: BTreeSet<usize>,
    ttl: CacheTtl,
}

impl Marks {
    /// The marks to emit, and how many boundaries were dropped for being past the limit.
    fn from(req: &ChatRequest) -> (Self, usize) {
        let mut placeable = Vec::new();
        for boundary in &req.cache {
            match *boundary {
                CacheBoundary::AfterTools if !req.tools.is_empty() => {
                    placeable.push(*boundary);
                }
                CacheBoundary::AfterSystem if !texts(&req.system).is_empty() => {
                    placeable.push(*boundary);
                }
                CacheBoundary::AfterMessage(i) if req.messages.get(i).is_some_and(has_content) => {
                    placeable.push(*boundary);
                }
                _ => {}
            }
        }

        let dropped = placeable.len().saturating_sub(MAX_BREAKPOINTS);
        let kept = &placeable[dropped..];

        let mut marks = Marks {
            ttl: req.cache_ttl,
            ..Marks::default()
        };
        for boundary in kept {
            match *boundary {
                CacheBoundary::AfterTools => marks.tools = true,
                CacheBoundary::AfterSystem => marks.system = true,
                CacheBoundary::AfterMessage(i) => {
                    marks.messages.insert(i);
                }
            }
        }
        (marks, dropped)
    }
}

fn has_content(m: &Message) -> bool {
    m.parts.iter().any(|p| match p {
        Part::Text(t) => !t.is_empty(),
        Part::ToolCall { .. } | Part::ToolResult { .. } | Part::Thinking { .. } | Part::Image(_) => true,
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

/// A cache mark; any lifetime but the 5-minute default is named.
fn ephemeral(ttl: CacheTtl) -> Value {
    match cache::wire_word(ttl) {
        Some(word) => json!({"type": "ephemeral", "ttl": word}),
        None => json!({"type": "ephemeral"}),
    }
}

fn map_tool_choice(choice: &ToolChoice, disable_parallel: bool) -> Value {
    let mut val = match choice {
        ToolChoice::Auto => json!({"type": "auto"}),
        ToolChoice::None => json!({"type": "none"}),
        ToolChoice::Required => json!({"type": "any"}),
        ToolChoice::Tool(name) => json!({"type": "tool", "name": name}),
    };
    if disable_parallel && choice != &ToolChoice::None {
        val["disable_parallel_tool_use"] = json!(true);
    }
    val
}

/// Maps unified messages into Anthropic wire messages.
///
/// Ensures:
/// - Roles strictly alternate between `"user"` and `"assistant"`
/// - Tool results land in a `"user"` message
/// - Thinking parts of every assistant turn go back unchanged, in the order they have in
///   the message (which is the order they arrived in)
/// - Cache control breakpoints land on the exact last content block of marked messages
fn map_messages(req: &ChatRequest, marks: &Marks) -> Result<Vec<WireMessage>, ProviderError> {
    let mut out: Vec<WireMessage> = Vec::new();

    for (i, m) in req.messages.iter().enumerate() {
        let wire_role = match m.role {
            Role::Assistant => "assistant",
            Role::User | Role::Tool => "user",
        };

        let mut blocks: Vec<WireContentBlock> = Vec::new();

        match m.role {
            Role::User | Role::Tool => {
                // Stable partition: images lead, retaining their relative order and that of the rest.
                for part in m.parts.iter().filter(|p| matches!(p, Part::Image(_)))
                    .chain(m.parts.iter().filter(|p| !matches!(p, Part::Image(_))))
                {
                    match part {
                        Part::Image(image) => {
                            use base64::Engine as _;
                            let block = json!({"type": "image", "source": {
                                "type": "base64", "media_type": image.kind.mime(),
                                "data": base64::engine::general_purpose::STANDARD.encode(&image.data),
                            }});
                            blocks.push(WireContentBlock::Raw(serde_json::value::to_raw_value(&block)
                                .map_err(|e| ProviderError::Decode { detail: e.to_string() })?));
                        }
                        Part::Text(t) if !t.is_empty() => {
                            blocks.push(WireContentBlock::Text {
                                kind: "text",
                                text: t.clone(),
                                cache_control: None,
                            });
                        }
                        Part::ToolResult {
                            id,
                            content,
                            is_error,
                        } => {
                            blocks.push(WireContentBlock::ToolResult {
                                kind: "tool_result",
                                tool_use_id: id.clone(),
                                content: content.clone(),
                                is_error: *is_error,
                                cache_control: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
            Role::Assistant => {
                for part in &m.parts {
                    match part {
                        Part::Thinking {
                            opaque:
                                Some(Opaque {
                                    format: WireFormat::Messages,
                                    raw,
                                }),
                            ..
                        } => {
                            let raw_val = RawValue::from_string(raw.clone()).map_err(|e| {
                                ProviderError::Decode {
                                    detail: format!("opaque thinking JSON: {e}"),
                                }
                            })?;
                            blocks.push(WireContentBlock::Raw(raw_val));
                        }
                        Part::Text(t) if !t.is_empty() => {
                            blocks.push(WireContentBlock::Text {
                                kind: "text",
                                text: t.clone(),
                                cache_control: None,
                            });
                        }
                        Part::ToolCall { id, name, args } => {
                            blocks.push(WireContentBlock::ToolUse {
                                kind: "tool_use",
                                id: id.clone(),
                                name: name.clone(),
                                input: args.clone(),
                                cache_control: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }

        // Apply cache breakpoint to the last block of message `i` if marked
        if marks.messages.contains(&i)
            && let Some(last_block) = blocks.last_mut()
        {
            last_block.set_cache_control(ephemeral(CacheTtl::FiveMinutes));
        }

        if blocks.is_empty() {
            continue;
        }

        // Merge consecutive turns with the same wire role
        if let Some(last_wire_msg) = out.last_mut()
            && last_wire_msg.role == wire_role
        {
            last_wire_msg.content.extend(blocks);
            continue;
        }

        out.push(WireMessage {
            role: wire_role,
            content: blocks,
        });
    }

    Ok(out)
}

// ---- Stream Parser ----

#[derive(Default)]
struct Parser {
    pending: VecDeque<StreamEvent>,
    model: Option<String>,
    response_id: Option<String>,
    stop: Option<StopReason>,
    usage: Option<Usage>,
    calls: BTreeMap<usize, (String, String, bool)>,
    thinking_blocks: BTreeMap<usize, (String, String)>,
    redacted_thinking: BTreeMap<usize, String>,
    /// `Done` has been queued; the end of the stream then adds nothing.
    done: bool,
}

impl Parser {
    fn feed(&mut self, data: &str) -> Result<(), ProviderError> {
        let chunk: Value = serde_json::from_str(data).map_err(|e| ProviderError::Decode {
            detail: format!("stream chunk: {e}"),
        })?;

        let event_type = chunk
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match event_type {
            "message_start" => {
                if let Some(model) = chunk.pointer("/message/model").and_then(Value::as_str) {
                    self.model = Some(model.to_string());
                }
                self.response_id = chunk
                    .pointer("/message/id")
                    .and_then(Value::as_str)
                    .filter(|i| !i.is_empty())
                    .map(String::from);
                if let Some(u) = chunk.pointer("/message/usage") {
                    let input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let cache_write = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cache_read = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    // Reasoning share is not reported separately by Anthropic Messages API; set to 0.
                    self.usage = Some(Usage {
                        input,
                        output: 0,
                        cache_read,
                        cache_write,
                        reasoning: 0,
                        cost_usd: None,
                        response_id: None,
                        cache_write_known: true,
                    });
                }
            }
            "content_block_start" => {
                let index = chunk.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let block = chunk.get("content_block");
                let b_type = block
                    .and_then(|b| b.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match b_type {
                    "tool_use" => {
                        let id = block
                            .and_then(|b| b.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let name = block
                            .and_then(|b| b.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        self.calls.insert(index, (id.clone(), name.clone(), true));
                        self.pending
                            .push_back(StreamEvent::ToolCallStart { index, id, name });
                    }
                    "thinking" => {
                        let initial = block
                            .and_then(|b| b.get("thinking"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        if !initial.is_empty() {
                            self.pending
                                .push_back(StreamEvent::ThinkingDelta(initial.clone()));
                        }
                        self.thinking_blocks.insert(index, (initial, String::new()));
                    }
                    "redacted_thinking" => {
                        let data = block
                            .and_then(|b| b.get("data"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        self.redacted_thinking.insert(index, data);
                    }
                    "text" => {
                        if let Some(t) = block.and_then(|b| b.get("text")).and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            self.pending
                                .push_back(StreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = chunk.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let delta = chunk.get("delta");
                let d_type = delta
                    .and_then(|d| d.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match d_type {
                    "text_delta" => {
                        if let Some(text) =
                            delta.and_then(|d| d.get("text")).and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            self.pending
                                .push_back(StreamEvent::TextDelta(text.to_string()));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(frag) = delta
                            .and_then(|d| d.get("partial_json"))
                            .and_then(Value::as_str)
                            && !frag.is_empty()
                        {
                            self.pending.push_back(StreamEvent::ToolCallArgs {
                                index,
                                fragment: frag.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(th) = delta
                            .and_then(|d| d.get("thinking"))
                            .and_then(Value::as_str)
                        {
                            if let Some((stored, _)) = self.thinking_blocks.get_mut(&index) {
                                stored.push_str(th);
                            }
                            if !th.is_empty() {
                                self.pending
                                    .push_back(StreamEvent::ThinkingDelta(th.to_string()));
                            }
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = delta
                            .and_then(|d| d.get("signature"))
                            .and_then(Value::as_str)
                            && let Some((_, stored_sig)) = self.thinking_blocks.get_mut(&index)
                        {
                            stored_sig.push_str(sig);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = chunk.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some((_, _, open)) = self.calls.get_mut(&index)
                    && *open
                {
                    *open = false;
                    self.pending.push_back(StreamEvent::ToolCallEnd { index });
                }
                if let Some((th_text, sig)) = self.thinking_blocks.remove(&index) {
                    let raw = json!({
                        "type": "thinking",
                        "thinking": th_text,
                        "signature": sig
                    })
                    .to_string();
                    let part = Part::Thinking {
                        text: Some(th_text),
                        opaque: Some(Opaque {
                            format: WireFormat::Messages,
                            raw,
                        }),
                    };
                    self.pending.push_back(StreamEvent::Thinking(part));
                }
                if let Some(data) = self.redacted_thinking.remove(&index) {
                    let raw = json!({
                        "type": "redacted_thinking",
                        "data": data
                    })
                    .to_string();
                    let part = Part::Thinking {
                        text: None,
                        opaque: Some(Opaque {
                            format: WireFormat::Messages,
                            raw,
                        }),
                    };
                    self.pending.push_back(StreamEvent::Thinking(part));
                }
            }
            "message_delta" => {
                if let Some(reason) = chunk.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop = Some(map_stop_reason(reason));
                }
                if let Some(out_tokens) = chunk
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    if let Some(u) = self.usage.as_mut() {
                        u.output = out_tokens;
                    } else {
                        self.usage = Some(Usage {
                            input: 0,
                            output: out_tokens,
                            cache_read: 0,
                            cache_write: 0,
                            reasoning: 0,
                            cost_usd: None,
                            response_id: None,
                            cache_write_known: true,
                        });
                    }
                }
            }
            "message_stop" => {
                self.close_open_calls();
                if let Some(mut u) = self.usage.take() {
                    u.response_id = self.response_id.take();
                    self.pending.push_back(StreamEvent::Usage(u));
                }
                let stop = self.stop.take().unwrap_or(StopReason::EndTurn);
                self.done = true;
                self.pending.push_back(StreamEvent::Done {
                    stop,
                    model_served: self.model.take(),
                });
            }
            "ping" => {
                // Ping events are explicitly ignored.
            }
            "error" => {
                let err_obj = chunk.get("error").unwrap_or(&chunk);
                return Err(stream_error(err_obj));
            }
            _ => {}
        }

        Ok(())
    }

    fn close_open_calls(&mut self) {
        for (index, (_, _, open)) in self.calls.iter_mut() {
            if *open {
                *open = false;
                self.pending
                    .push_back(StreamEvent::ToolCallEnd { index: *index });
            }
        }
    }

    fn finish(&mut self) -> Result<(), ProviderError> {
        if self.done {
            return Ok(());
        }
        let Some(stop) = self.stop.take() else {
            return Err(ProviderError::Network {
                detail: "stream ended before a finish reason".into(),
            });
        };
        self.close_open_calls();
        if let Some(mut u) = self.usage.take() {
            u.response_id = self.response_id.take();
            self.pending.push_back(StreamEvent::Usage(u));
        }
        self.done = true;
        self.pending.push_back(StreamEvent::Done {
            stop,
            model_served: self.model.take(),
        });
        Ok(())
    }
}

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "content_filter" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_string()),
    }
}

fn stream_error(err: &Value) -> ProviderError {
    let err_type = err.get("type").and_then(Value::as_str).unwrap_or_default();
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let lower = message.to_ascii_lowercase();

    match err_type {
        "overloaded_error" => ProviderError::Server { status: 529 },
        "rate_limit_error" => ProviderError::RateLimited { reset: None },
        "authentication_error" => ProviderError::Auth,
        _ if is_context_error(&lower) => ProviderError::ContextTooLong,
        _ => ProviderError::BadRequest {
            message: if message.is_empty() {
                err.to_string()
            } else {
                message.to_string()
            },
        },
    }
}

/// Turns SSE data payloads into stream events. Stops after the first error.
pub fn events(
    data: impl Stream<Item = Result<String, ProviderError>> + Send + 'static,
) -> EventStream {
    let state = (Box::pin(data), Parser::default(), false);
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
