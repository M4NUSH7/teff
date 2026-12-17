//! Prompt caching per call: [`shape`] turns the boundaries `Context::request` proposes into the
//! ones the agent's [`CachePolicy`] asks for, and [`MissTracker`] names why a call that should
//! have read the cache did not.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use teff_provider::cache::{CacheMode, min_prefix};
use teff_provider::fallback::ModelKey;
use teff_provider::{CacheBoundary, CacheTtl, ChatRequest, Message, ModelEntry, Part, Role, Usage};

use crate::config::cache::{Breakpoints, CachePolicy};
use crate::tokens;

/// Explicit caches hold at most this many boundaries.
const MAX_BOUNDARIES: usize = 4;

/// Applies `policy` to a request `Context::request` built: which boundaries, the ttl, and no
/// boundaries at all when the prefix is shorter than the minimum the provider caches.
pub fn shape(req: &mut ChatRequest, policy: &CachePolicy, entry: &ModelEntry) {
    req.cache_ttl = policy.ttl;
    if !policy.enabled || policy.breakpoints == Breakpoints::Off {
        req.cache.clear();
        return;
    }
    // The context proposes the end of the history; the trailing dynamic message is not part
    // of it.
    let last = req
        .cache
        .iter()
        .filter_map(|b| match b {
            CacheBoundary::AfterMessage(i) => Some(*i),
            _ => None,
        })
        .max();
    let mut cache = vec![CacheBoundary::AfterTools];
    match policy.breakpoints {
        Breakpoints::Tools => {}
        Breakpoints::ToolsSystem => cache.push(CacheBoundary::AfterSystem),
        Breakpoints::Auto => {
            cache.push(CacheBoundary::AfterSystem);
            if let Some(last) = last {
                if let Some(p) = previous_turn_end(req.messages.get(..=last).unwrap_or(&req.messages)) {
                    cache.push(CacheBoundary::AfterMessage(p));
                }
                cache.push(CacheBoundary::AfterMessage(last));
            }
        }
        Breakpoints::Off => unreachable!("cleared above"),
    }
    if cache.len() > MAX_BOUNDARIES {
        cache.drain(..cache.len() - MAX_BOUNDARIES);
    }
    req.cache = cache;
    // The estimate is only worth its cost (the encoding loads on first use) against a minimum.
    let min = policy.min_prefix_tokens.unwrap_or_else(|| min_prefix(entry));
    if min > 0 && prefix_tokens(req) < min {
        req.cache.clear();
    }
}

/// The last message before the most recent user message that is not a tool result: the end of
/// the previous turn. `None` when `history` holds one turn.
fn previous_turn_end(history: &[Message]) -> Option<usize> {
    let opens = history.iter().rposition(|m| {
        m.role == Role::User && !m.parts.iter().all(|p| matches!(p, Part::ToolResult { .. }))
    })?;
    opens.checked_sub(1)
}

/// Estimated tokens from the start of the prompt to the last boundary of `req.cache`.
fn prefix_tokens(req: &ChatRequest) -> u64 {
    let Some(last) = req.cache.last() else { return 0 };
    let mut n = tools_tokens(req);
    let messages = match *last {
        CacheBoundary::AfterTools => 0,
        CacheBoundary::AfterSystem => {
            n += parts_tokens(&req.system);
            0
        }
        CacheBoundary::AfterMessage(i) => {
            n += parts_tokens(&req.system);
            (i + 1).min(req.messages.len())
        }
    };
    n + req.messages[..messages].iter().map(|m| parts_tokens(&m.parts)).sum::<u64>()
}

/// Estimated tokens of the whole prompt.
fn prompt_tokens(req: &ChatRequest) -> u64 {
    tools_tokens(req) + parts_tokens(&req.system) + req.messages.iter().map(|m| parts_tokens(&m.parts)).sum::<u64>()
}

fn tools_tokens(req: &ChatRequest) -> u64 {
    req.tools
        .iter()
        .map(|t| (tokens::count(&t.name) + tokens::count(&t.description) + tokens::count(&t.schema.to_string())) as u64)
        .sum()
}

fn parts_tokens(parts: &[Part]) -> u64 {
    parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => tokens::count(t),
            Part::Image(image) => teff_provider::image_tokens(image.width, image.height) as usize,
            Part::ToolCall { name, args, .. } => tokens::count(name) + tokens::count(&args.to_string()),
            Part::ToolResult { content, .. } => tokens::count(content),
            Part::Thinking { text, .. } => text.as_deref().map_or(0, tokens::count),
        } as u64)
        .sum()
}

/// Why a call with caching on read nothing from the cache; exactly one per miss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMiss {
    ToolsChanged,
    SystemChanged,
    /// Longer than the ttl since the previous call on the model.
    Expired,
    /// The prefix is below the minimum the provider caches.
    TooShort,
    /// The model or provider does not cache.
    NotCached,
    /// The history was rewritten (compaction): one accepted miss.
    Compacted,
    /// Nothing above explains it.
    Other,
}

impl CacheMiss {
    /// The `usage_log.cache_miss` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolsChanged => "tools_changed",
            Self::SystemChanged => "system_changed",
            Self::Expired => "expired",
            Self::TooShort => "too_short",
            Self::NotCached => "not_cached",
            Self::Compacted => "compacted",
            Self::Other => "other",
        }
    }
}

/// What the request about to go out looks like.
#[derive(Clone, Copy, Debug)]
struct Pending {
    on: bool,
    mode: CacheMode,
    ttl: CacheTtl,
    too_short: bool,
    tools: u64,
    system: u64,
    epoch: u32,
}

/// The previous finished call on a model.
#[derive(Clone, Copy, Debug)]
struct Previous {
    tools: u64,
    system: u64,
    epoch: u32,
    at: SystemTime,
}

/// One per agent: the request about to go out, and the previous call on each model.
#[derive(Debug, Default)]
pub struct MissTracker {
    pending: Option<Pending>,
    previous: HashMap<ModelKey, Previous>,
}

impl MissTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Notes the shaped request `req` before it is sent. `min` is the minimum prefix in force
    /// (the policy's, else the provider's).
    pub fn before(&mut self, req: &ChatRequest, epoch: u32, mode: CacheMode, policy: &CachePolicy, min: u64) {
        let on = policy.enabled && policy.breakpoints != Breakpoints::Off;
        let too_short = match mode {
            // `shape` cleared the boundaries for the minimum.
            CacheMode::Explicit => req.cache.is_empty(),
            CacheMode::Implicit => req.cache.is_empty() || (min > 0 && prompt_tokens(req) < min),
            CacheMode::None => false,
        };
        self.pending = Some(Pending {
            on,
            mode,
            ttl: policy.ttl,
            too_short,
            tools: digest(&req.tools),
            system: digest(&req.system),
            epoch,
        });
    }

    /// The reason the call that `before` noted missed the cache, if it did. The first call on a
    /// model writes the cache and is no miss; a call with caching off records nothing.
    pub fn after(&mut self, usage: &Usage, key: &ModelKey, now: SystemTime) -> Option<CacheMiss> {
        let call = self.pending.take()?;
        let previous = self.previous.insert(
            key.clone(),
            Previous {
                tools: call.tools,
                system: call.system,
                epoch: call.epoch,
                at: now,
            },
        )?;
        if !call.on || usage.cache_read > 0 {
            return None;
        }
        let ttl = match (call.mode, call.ttl) {
            (CacheMode::Explicit, CacheTtl::OneHour) => Duration::from_secs(3600),
            (CacheMode::Explicit, CacheTtl::Other(secs)) => Duration::from_secs(u64::from(secs)),
            _ => Duration::from_secs(300),
        };
        let since = now.duration_since(previous.at).unwrap_or(Duration::ZERO);
        Some(if call.mode == CacheMode::None {
            CacheMiss::NotCached
        } else if call.too_short {
            CacheMiss::TooShort
        } else if call.tools != previous.tools {
            CacheMiss::ToolsChanged
        } else if call.system != previous.system {
            CacheMiss::SystemChanged
        } else if call.epoch != previous.epoch {
            CacheMiss::Compacted
        } else if since > ttl {
            CacheMiss::Expired
        } else {
            CacheMiss::Other
        })
    }
}

fn digest(v: &impl std::fmt::Debug) -> u64 {
    let hex = crate::sha::sha256_hex(format!("{v:?}").as_bytes());
    u64::from_str_radix(&hex[..16], 16).unwrap_or(0)
}
