//! `cache::MissTracker`: no reason for the first call on a model, one reason per miss, nothing
//! with caching off.

use std::time::{Duration, SystemTime};

use teff_core::cache::{CacheMiss, MissTracker};
use teff_core::config::cache::{Breakpoints, CachePolicy};
use teff_provider::cache::CacheMode;
use teff_provider::fallback::ModelKey;
use teff_provider::{CacheBoundary, CacheTtl, ChatRequest, Message, Part, ToolSpec, Usage};

fn key(model: &str) -> ModelKey {
    ModelKey {
        provider: "p".into(),
        model: model.into(),
    }
}

fn req() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        system: vec![Part::Text("sys".into())],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Reads.".into(),
            schema: serde_json::json!({}),
        }],
        messages: vec![Message::user("hi")],
        cache: vec![CacheBoundary::AfterTools, CacheBoundary::AfterSystem, CacheBoundary::AfterMessage(0)],
        ..Default::default()
    }
}

const ON: CachePolicy = CachePolicy::DEFAULT;

fn hit() -> Usage {
    Usage {
        input: 10,
        cache_read: 900,
        ..Default::default()
    }
}

fn cold() -> Usage {
    Usage {
        input: 900,
        cache_write: 900,
        ..Default::default()
    }
}

/// A tracker that has made one call on `m` at `t0` with `req()`.
fn warmed(mode: CacheMode, t0: SystemTime) -> MissTracker {
    let mut t = MissTracker::new();
    t.before(&req(), 0, mode, &ON, 0);
    assert_eq!(t.after(&cold(), &key("m"), t0), None, "the first call writes the cache");
    t
}

#[test]
fn the_first_call_on_each_model_is_a_write() {
    let t0 = SystemTime::now();
    let mut t = warmed(CacheMode::Explicit, t0);
    t.before(&req(), 0, CacheMode::Explicit, &ON, 0);
    assert_eq!(t.after(&cold(), &key("other"), t0), None, "another model starts its own cache");
    t.before(&req(), 0, CacheMode::Explicit, &ON, 0);
    assert_eq!(t.after(&hit(), &key("m"), t0 + Duration::from_secs(1)), None, "a hit is no miss");
    // `after` without a `before` reports nothing.
    assert_eq!(t.after(&cold(), &key("m"), t0), None);
}

#[test]
fn each_reason_from_a_constructed_sequence() {
    let t0 = SystemTime::now();
    let soon = t0 + Duration::from_secs(10);
    let case = |mode: CacheMode, change: &dyn Fn(&mut ChatRequest, &mut u32, &mut u64), at: SystemTime, policy: CachePolicy| {
        let mut t = warmed(mode, t0);
        let (mut r, mut epoch, mut min) = (req(), 0u32, 0u64);
        change(&mut r, &mut epoch, &mut min);
        t.before(&r, epoch, mode, &policy, min);
        t.after(&cold(), &key("m"), at)
    };
    let same = |_: &mut ChatRequest, _: &mut u32, _: &mut u64| {};

    assert_eq!(case(CacheMode::None, &same, soon, ON), Some(CacheMiss::NotCached));
    // Explicit: `shape` cleared the boundaries for the minimum.
    let cleared = |r: &mut ChatRequest, _: &mut u32, _: &mut u64| r.cache.clear();
    assert_eq!(case(CacheMode::Explicit, &cleared, soon, ON), Some(CacheMiss::TooShort));
    // Implicit: the whole prompt is below the minimum.
    let short = |_: &mut ChatRequest, _: &mut u32, min: &mut u64| *min = 1_000_000;
    assert_eq!(case(CacheMode::Implicit, &short, soon, ON), Some(CacheMiss::TooShort));
    let tools = |r: &mut ChatRequest, _: &mut u32, _: &mut u64| r.tools[0].description = "Reads files.".into();
    assert_eq!(case(CacheMode::Explicit, &tools, soon, ON), Some(CacheMiss::ToolsChanged));
    let system = |r: &mut ChatRequest, _: &mut u32, _: &mut u64| r.system.push(Part::Text("more".into()));
    assert_eq!(case(CacheMode::Explicit, &system, soon, ON), Some(CacheMiss::SystemChanged));
    let compacted = |_: &mut ChatRequest, epoch: &mut u32, _: &mut u64| *epoch = 1;
    assert_eq!(case(CacheMode::Explicit, &compacted, soon, ON), Some(CacheMiss::Compacted));
    let late = t0 + Duration::from_secs(301);
    assert_eq!(case(CacheMode::Explicit, &same, late, ON), Some(CacheMiss::Expired));
    assert_eq!(case(CacheMode::Implicit, &same, late, ON), Some(CacheMiss::Expired));
    assert_eq!(case(CacheMode::Explicit, &same, soon, ON), Some(CacheMiss::Other));

    // The 1-hour ttl counts on explicit caches only.
    let hour = CachePolicy {
        ttl: CacheTtl::OneHour,
        ..ON
    };
    assert_eq!(case(CacheMode::Explicit, &same, late, hour), Some(CacheMiss::Other));
    assert_eq!(case(CacheMode::Explicit, &same, t0 + Duration::from_secs(3601), hour), Some(CacheMiss::Expired));
    assert_eq!(case(CacheMode::Implicit, &same, late, hour), Some(CacheMiss::Expired));

    // The first reason that applies wins.
    let both = |r: &mut ChatRequest, epoch: &mut u32, _: &mut u64| {
        r.system.push(Part::Text("more".into()));
        *epoch = 1;
    };
    assert_eq!(case(CacheMode::Explicit, &both, late, ON), Some(CacheMiss::SystemChanged));
}

#[test]
fn caching_off_records_nothing() {
    let t0 = SystemTime::now();
    for off in [
        CachePolicy {
            enabled: false,
            ..ON
        },
        CachePolicy {
            breakpoints: Breakpoints::Off,
            ..ON
        },
    ] {
        let mut t = warmed(CacheMode::Explicit, t0);
        let mut r = req();
        r.cache.clear();
        t.before(&r, 0, CacheMode::Explicit, &off, 0);
        assert_eq!(t.after(&cold(), &key("m"), t0 + Duration::from_secs(900)), None);
    }
}

#[test]
fn reasons_name_the_store_values() {
    let all = [
        (CacheMiss::ToolsChanged, "tools_changed"),
        (CacheMiss::SystemChanged, "system_changed"),
        (CacheMiss::Expired, "expired"),
        (CacheMiss::TooShort, "too_short"),
        (CacheMiss::NotCached, "not_cached"),
        (CacheMiss::Compacted, "compacted"),
        (CacheMiss::Other, "other"),
    ];
    for (miss, text) in all {
        assert_eq!(miss.as_str(), text);
    }
}
