//! How a model caches a prompt prefix (plan 5.1): at the explicit marks the adapter places,
//! on its own, or not at all; and the shortest prefix it caches.

use crate::provider::{ModelEntry, ProviderEntry};
use crate::types::{CacheTtl, WireFormat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMode {
    /// Only at `cache_control` marks: Messages, and Chat Completions models with
    /// `caps.cache_breakpoints`. The ttl applies.
    Explicit,
    /// The provider caches a repeated prefix by itself; marks and ttl are ignored.
    Implicit,
    /// Nothing is cached.
    None,
}

/// The mode of `entry` served by `provider`.
pub fn mode(entry: &ModelEntry, provider: &ProviderEntry) -> CacheMode {
    mode_for(entry, provider.local)
}

/// [`mode`] where only the provider's `local` flag is known.
pub fn mode_for(entry: &ModelEntry, local: bool) -> CacheMode {
    if local {
        return CacheMode::None;
    }
    match entry.format {
        WireFormat::Messages => CacheMode::Explicit,
        WireFormat::ChatCompletions if entry.caps.cache_breakpoints => CacheMode::Explicit,
        WireFormat::ChatCompletions if entry.price.is_some_and(|p| p.cache_read.is_some()) => {
            CacheMode::Implicit
        }
        WireFormat::ChatCompletions => CacheMode::None,
        WireFormat::Responses | WireFormat::Gemini => CacheMode::Implicit,
        WireFormat::Decisions => CacheMode::None,
    }
}

// [SOT:cache:lifetime] The lifetimes `provider` takes for `entry`; empty when nothing is known.
pub fn accepted(entry: &ModelEntry, provider: &ProviderEntry) -> &'static [CacheTtl] {
    let _ = (entry, provider);
    &[]
}

/// The lifetime to send for `asked` where only `accepted` ones are taken.
pub fn fit(asked: CacheTtl, accepted: &[CacheTtl]) -> CacheTtl {
    let _ = accepted;
    asked
}

/// The model's minimum cacheable prefix; unknown models use 1024, uncached models 0.
// [SOT:cost:cache] Published model-prefix minimums; callers may override them in cache policy.
pub fn min_prefix(entry: &ModelEntry) -> u64 {
    if mode_for(entry, false) == CacheMode::None {
        return 0;
    }
    let tail = entry.id.rsplit('/').next().unwrap_or(&entry.id);
    let model = tail.split('@').next().unwrap_or(tail).replace('.', "-");
    // Provider-prefixed ids (`anthropic.claude-...`, `us.anthropic.claude-...`) match like the bare id.
    let model = model.find("claude-").or_else(|| model.find("gemini-")).map_or(model.as_str(), |at| &model[at..]);
    let minimums = [
        // These model minimums: https://platform.claude.com/docs/en/build-with-claude/prompt-caching#cache-limitations
        ("claude-fable-5", 512),
        ("claude-mythos-5", 512),
        ("claude-opus-5", 512),
        ("claude-sonnet-5-5", 512),
        ("claude-haiku-5-5", 512),
        ("claude-mythos-preview", 2048),
        ("claude-opus-4-7", 2048),
        ("claude-opus-4-6", 4096),
        ("claude-opus-4-5", 4096),
        ("claude-haiku-4-5", 4096),
        ("claude-3-5-haiku", 2048),
        ("claude-3-haiku", 2048),
        // These model minimums: https://ai.google.dev/gemini-api/docs/caching#implicit-caching
        ("gemini-2-5-flash", 2048),
        ("gemini-2-5-pro", 2048),
        ("gemini-3-1-pro", 4096),
        ("gemini-3-5-flash", 4096),
        ("gemini-3-6-flash", 4096),
        ("gemini-3-7-flash", 4096),
        ("gemini-3-8-flash", 4096),
        ("gemini-4-argon", 4096),
    ];
    minimums
        .iter()
        .find_map(|(prefix, minimum)| {
            model.strip_prefix(*prefix)
                .filter(|suffix| suffix.is_empty() || suffix.starts_with('-'))
                .map(|_| *minimum)
        })
        .unwrap_or(1024)
}
