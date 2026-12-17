//! The unified request, message, stream-event and usage types every adapter maps to and
//! from. Nothing here knows about a wire format except [`WireFormat`] itself.

use std::pin::Pin;

use futures_util::Stream;
use serde::{Deserialize, Serialize};

use crate::error::ProviderError;

/// The four wire formats of a model, and `Decisions`, the format of a provider that serves typed decisions only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireFormat {
    ChatCompletions,
    Responses,
    Messages,
    Gemini,
    // [SOT:provider:decisions-format] A provider that serves typed decisions on the Jev wire and nothing else.
    Decisions,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub system: Vec<Part>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub tool_choice: ToolChoice,
    /// Ordered; adapters emit them where the wire format supports breakpoints, or ignore them.
    pub cache: Vec<CacheBoundary>,
    pub max_output: Option<u32>,
    pub effort: Option<Effort>,
    pub parallel_tools: Option<bool>,
    /// Stable id of the conversation. Sent where a provider routes or caches by session.
    pub session: Option<String>,
    /// How long explicit cache marks ask the provider to keep the prefix.
    pub cache_ttl: CacheTtl,
}

impl ChatRequest {
    pub(crate) fn validate_images(&self) -> Result<(), ProviderError> {
        if self.system.iter().any(|p| matches!(p, Part::Image(_)))
            || self.messages.iter().any(|m| {
                m.role != Role::User && m.parts.iter().any(|p| matches!(p, Part::Image(_)))
            })
        {
            return Err(ProviderError::BadRequest {
                message: "images are only valid in user messages".into(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageType {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageType {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    pub fn from_mime(s: &str) -> Option<Self> {
        match s {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub kind: ImageType,
    pub data: std::sync::Arc<[u8]>,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
}

/// Estimated input tokens, clamped to the supported image budget.
pub fn image_tokens(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height) / 750).clamp(85, 1_600)
}

/// The lifetime an explicit cache mark asks for; ignored where caching is implicit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheTtl {
    #[default]
    FiveMinutes,
    OneHour,
    /// Any other lifetime, in seconds.
    Other(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheBoundary {
    AfterTools,
    AfterSystem,
    /// After the message at this index of [`ChatRequest::messages`].
    AfterMessage(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    // [SOT:provider:effort-none] the effort level that asks for no extended thinking.
    None,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::None => "none",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Required,
    Tool(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub schema: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message {
            role: Role::User,
            parts: vec![Part::Text(text.into())],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Image(Image),
    ToolCall {
        id: String,
        name: String,
        args: serde_json::Value,
    },
    ToolResult {
        id: String,
        content: String,
        is_error: bool,
    },
    /// `opaque` is echoed back to the provider byte for byte; `text` is for display only.
    Thinking {
        text: Option<String>,
        opaque: Option<Opaque>,
    },
}

/// A provider's reasoning payload, kept as the exact JSON text it arrived as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opaque {
    pub format: WireFormat,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    /// A complete thinking part, carrying the opaque payload when the provider sent one.
    Thinking(Part),
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallArgs {
        index: usize,
        fragment: String,
    },
    ToolCallEnd {
        index: usize,
    },
    Usage(Usage),
    Done {
        stop: StopReason,
        model_served: Option<String>,
    },
}

/// One rule for every adapter: `input` excludes tokens read from or written to cache;
/// `output` counts every generated token including reasoning; `reasoning` is the
/// reasoning share of `output`, informational and never added again.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    /// Filled only when the provider reports a cost.
    pub cost_usd: Option<f64>,
    /// The provider's response id, when the wire carries one.
    pub response_id: Option<String>,
    /// False when the wire reported no cache-creation count, so `cache_write` is unknown.
    pub cache_write_known: bool,
}

impl Default for Usage {
    fn default() -> Self {
        Usage {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            reasoning: 0,
            cost_usd: None,
            response_id: None,
            cache_write_known: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    ContentFilter,
    Safety,
    Recitation,
    Other(String),
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn mime_and_token_estimates() {
        for kind in [ImageType::Png, ImageType::Jpeg, ImageType::Gif, ImageType::Webp] {
            assert_eq!(ImageType::from_mime(kind.mime()), Some(kind));
            assert_eq!(serde_json::from_str::<ImageType>(&serde_json::to_string(&kind).unwrap()).unwrap(), kind);
        }
        assert_eq!(ImageType::from_mime("image/unknown"), None);
        assert_eq!(image_tokens(0, 0), 85);
        assert_eq!(image_tokens(4, 4), 85);
        assert_eq!(image_tokens(750, 300), 300);
        assert_eq!(image_tokens(1568, 1568), 1600);
        assert_eq!(image_tokens(u32::MAX, u32::MAX), 1600);
    }
}
