//! How a model caches a prompt prefix (plan 5.1): at the explicit marks the adapter places,
//! on its own, or not at all; and the shortest prefix it caches.

use std::collections::BTreeMap;
use std::sync::Mutex;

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

const BOTH: &[CacheTtl] = &[CacheTtl::FiveMinutes, CacheTtl::OneHour];

/// Hosts whose explicit marks take only these lifetimes; a new provider is one line.
const KNOWN_HOSTS: &[(&str, &[CacheTtl])] = &[("api.anthropic.com", BOTH), ("openrouter.ai", BOTH)];

/// The host of `url`, lower case, without scheme, credentials, port or path.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    host.split(':').next().unwrap_or(host).to_ascii_lowercase()
}

// [SOT:cache:lifetime] The lifetimes `provider` takes for `entry`; empty when nothing is known.
pub fn accepted(entry: &ModelEntry, provider: &ProviderEntry) -> &'static [CacheTtl] {
    if mode(entry, provider) != CacheMode::Explicit {
        return &[];
    }
    let host = host_of(provider.base_for(entry));
    match KNOWN_HOSTS.iter().find(|(known, _)| *known == host) {
        Some((_, lifetimes)) => *lifetimes,
        None => &[],
    }
}

/// The lifetime in seconds.
pub fn seconds(ttl: CacheTtl) -> u32 {
    match ttl {
        CacheTtl::FiveMinutes => 300,
        CacheTtl::OneHour => 3600,
        CacheTtl::Other(secs) => secs,
    }
}

/// The lifetime to send for `asked` where only `accepted` ones are taken: the shortest that
/// covers `asked`, else the longest; `asked` itself when nothing is known.
pub fn fit(asked: CacheTtl, accepted: &[CacheTtl]) -> CacheTtl {
    let wanted = seconds(asked);
    accepted
        .iter()
        .copied()
        .filter(|ttl| seconds(*ttl) >= wanted)
        .min_by_key(|ttl| seconds(*ttl))
        .or_else(|| accepted.iter().copied().max_by_key(|ttl| seconds(*ttl)))
        .unwrap_or(asked)
}

/// The word a mark names the lifetime with (`36m`, `2h`); none for the 5-minute default.
pub(crate) fn wire_word(ttl: CacheTtl) -> Option<String> {
    let secs = seconds(ttl);
    if secs == 0 || secs == 300 {
        return None;
    }
    Some(if secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    })
}

/// The lifetime as a user reads it: `36 minutes`, `1 hour`.
pub(crate) fn words(ttl: CacheTtl) -> String {
    let secs = seconds(ttl);
    let (n, unit) = if secs.is_multiple_of(3600) {
        (secs / 3600, "hour")
    } else if secs.is_multiple_of(60) {
        (secs / 60, "minute")
    } else {
        (secs, "second")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

type Refused = BTreeMap<String, Vec<CacheTtl>>;

/// What one adapter learned about lifetimes: the values a model refused, and what the user was told.
#[derive(Debug, Default)]
pub(crate) struct Lifetimes {
    refused: Mutex<Refused>,
    said: Mutex<BTreeMap<String, String>>,
    queue: Mutex<Vec<String>>,
}

impl Lifetimes {
    /// The lifetime to send for `model`: the fit, never a value the model refused.
    pub(crate) fn resolve(&self, model: &ModelEntry, provider: &ProviderEntry, asked: CacheTtl) -> CacheTtl {
        let refused = self
            .refused
            .lock()
            .map(|r| r.get(&model.id).cloned().unwrap_or_default())
            .unwrap_or_default();
        if refused.is_empty() {
            return fit(asked, accepted(model, provider));
        }
        let left: Vec<CacheTtl> = BOTH
            .iter()
            .copied()
            .filter(|ttl| !refused.iter().any(|r| seconds(*r) == seconds(*ttl)))
            .collect();
        fit(asked, &left)
    }

    /// Tells the user once that a known provider keeps other lifetimes than `asked`.
    pub(crate) fn note_fit(&self, model: &ModelEntry, provider: &ProviderEntry, asked: CacheTtl) {
        let known = accepted(model, provider);
        let used = self.resolve(model, provider, asked);
        let refused = self.refused.lock().is_ok_and(|r| r.contains_key(&model.id));
        if known.is_empty() || refused || seconds(used) == seconds(asked) {
            return;
        }
        let list = known.iter().map(|ttl| words(*ttl)).collect::<Vec<_>>().join(" or ");
        self.say(
            &model.id,
            format!("fit:{}", seconds(asked)),
            format!("{}: {} keeps a cache for {list}; using {}", words(asked), provider.name, words(used)),
        );
    }

    /// Notes that `model` refused `sent`, and tells the user once what is used instead.
    pub(crate) fn refuse(&self, model: &ModelEntry, provider: &ProviderEntry, asked: CacheTtl, sent: CacheTtl) {
        if let Ok(mut refused) = self.refused.lock() {
            refused.entry(model.id.clone()).or_default().push(sent);
        }
        let used = self.resolve(model, provider, asked);
        self.say(
            &model.id,
            format!("refused:{}:{}", seconds(asked), seconds(used)),
            format!("{}: {} refused this cache lifetime; using {}", words(asked), provider.name, words(used)),
        );
    }

    fn say(&self, model: &str, kind: String, text: String) {
        let Ok(mut said) = self.said.lock() else {
            return;
        };
        if said.insert(format!("cache-ttl:{kind}:{model}"), text.clone()).is_none()
            && let Ok(mut queue) = self.queue.lock()
        {
            queue.push(text);
        }
    }

    /// Every text said so far.
    pub(crate) fn said(&self) -> Vec<String> {
        self.said.lock().map(|s| s.values().cloned().collect()).unwrap_or_default()
    }

    /// The texts not yet taken.
    pub(crate) fn take(&self) -> Vec<String> {
        self.queue.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }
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
