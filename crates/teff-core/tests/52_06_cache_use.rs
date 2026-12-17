//! The lifetime in use, not the one asked, is what idle compaction, the keepalive, the miss reasons and the notice go by.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use teff_core::cache::{CacheMiss, MissTracker, shape};
use teff_core::config::cache::CachePolicy;
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, Workflow};
use teff_core::kernel::idle::due;
use teff_core::kernel::keepalive::KeepPlan;
use teff_core::models::{Models, RoleModels};
use teff_core::protocol::{Event, Role, TextKind};
use teff_core::providers::registry;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_provider::cache::CacheMode;
use teff_provider::fallback::ModelKey;
use teff_provider::{
    CacheBoundary, CacheTtl, ChatRequest, EventStream, Message, ModelEntry, Part, Provider, ProviderError, Secret,
    ToolSpec, Usage,
};

const BASE: &str = "http://127.0.0.1:9/v1";
const MODEL: &str = "claude-haiku-4-5";
const NOTICE: &str = "36 minutes: Anthropic keeps a cache for 5 minutes or 1 hour; using 1 hour";

/// Models over the `anthropic` provider (at `base` when given) with `cache.ttl` set to `ttl`.
fn built(ttl: &str, base: Option<&str>) -> (tempfile::TempDir, RoleModels) {
    let mut config = Config::default();
    config.cache.ttl = Some(ttl.into());
    if let Some(base) = base {
        config.providers.insert("anthropic".into(), ProviderCfg { base_url: Some(base.into()), ..Default::default() });
    }
    let workflow: Workflow =
        serde_json::from_value(json!({"version": 1, "roles": {"orchestrator": [format!("anthropic/{MODEL}")]}})).unwrap();
    let settings = Settings { config, workflow, instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() };
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dummy = ScriptedProvider::new(vec![]);
    let models = RoleModels::from_parts(
        Arc::new(settings),
        registry,
        dir.path().join("exhausted.json"),
        Arc::new(move |_e, _m, _k| Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    );
    (dir, models)
}

fn in_use(models: &RoleModels) -> CacheTtl {
    models.cache_policy(Role::Orchestrator).ttl
}

fn key() -> ModelKey {
    ModelKey { provider: "anthropic".into(), model: MODEL.into() }
}

fn entry_of(models: &RoleModels) -> ModelEntry {
    models.provider_entries().into_iter().find(|p| p.id == "anthropic").unwrap().model_or_default(MODEL)
}

fn length(ttl: CacheTtl) -> Duration {
    match ttl {
        CacheTtl::FiveMinutes => Duration::from_secs(300),
        CacheTtl::OneHour => Duration::from_secs(3600),
        CacheTtl::Other(secs) => Duration::from_secs(u64::from(secs)),
    }
}

#[test]
fn idle_waits_for_the_lifetime_in_use() {
    for (asked, used) in [("36m", CacheTtl::OneHour), ("3h", CacheTtl::OneHour), ("2m", CacheTtl::FiveMinutes), ("5m", CacheTtl::FiveMinutes), ("1h", CacheTtl::OneHour)] {
        let (_dir, models) = built(asked, None);
        assert_eq!(in_use(&models), used, "{asked} on a provider with 5m and 1h");
    }
    let (_dir, hosted) = built("36m", None);
    let ttl = length(in_use(&hosted));
    assert!(!due(true, Duration::from_secs(2200), ttl, 0.5, 0.30, false), "the cache lives for an hour: not due at 36 minutes");
    assert!(due(true, Duration::from_secs(3540), ttl, 0.5, 0.30, false), "due a minute before the hour");

    // An address nothing is known of gets the asked value, so the cache is counted by it.
    let (_dir, local) = built("36m", Some(BASE));
    assert_eq!(in_use(&local), CacheTtl::Other(2160));
    assert!(due(true, Duration::from_secs(2100), length(in_use(&local)), 0.5, 0.30, false));
}

fn plan(asked: &str, base: Option<&str>) -> Option<KeepPlan> {
    let (_dir, models) = built(asked, base);
    let entry = entry_of(&models);
    let mut req = ChatRequest::default();
    shape(&mut req, &models.cache_policy(Role::Orchestrator), &entry);
    KeepPlan::for_cache(models.cache_mode(&key(), &entry), req.cache_ttl)
}

#[test]
fn keepalive_pings_only_when_five_minutes_is_in_use() {
    let pings = Some(KeepPlan { interval: Duration::from_secs(270), max: 6 });
    assert_eq!(plan("2m", None), pings, "2m is kept as 5m: the pings stay");
    assert_eq!(plan("5m", None), pings);
    assert_eq!(plan("36m", None), None, "36m is kept as 1h: no pings");
    assert_eq!(plan("1h", None), None);
    assert_eq!(plan("2m", Some(BASE)), None, "2m is sent as it is: not the 5-minute cache");
}

fn req() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        system: vec![Part::Text("sys".into())],
        tools: vec![ToolSpec { name: "read".into(), description: "Reads.".into(), schema: json!({}) }],
        messages: vec![Message::user("hi")],
        cache: vec![CacheBoundary::AfterTools, CacheBoundary::AfterSystem, CacheBoundary::AfterMessage(0)],
        ..Default::default()
    }
}

/// The reason the second call, `after` the first and reading nothing, gives under `policy`.
fn missed(policy: CachePolicy, after: Duration) -> Option<CacheMiss> {
    let key = ModelKey { provider: "p".into(), model: "m".into() };
    let cold = Usage { input: 900, cache_write: 900, ..Default::default() };
    let t0 = SystemTime::now();
    let mut tracker = MissTracker::new();
    tracker.before(&req(), 0, CacheMode::Explicit, &CachePolicy::DEFAULT, 0);
    assert_eq!(tracker.after(&cold, &key, t0), None, "the first call writes the cache");
    tracker.before(&req(), 0, CacheMode::Explicit, &policy, 0);
    tracker.after(&cold, &key, t0 + after)
}

#[test]
fn miss_reason_counts_with_the_lifetime_in_use() {
    let minutes = |m: u64| Duration::from_secs(m * 60);
    // Sent as asked: 36 minutes.
    let custom = CachePolicy { ttl: CacheTtl::Other(2160), ..CachePolicy::DEFAULT };
    assert_eq!(missed(custom, minutes(30)), Some(CacheMiss::Other), "inside 36 minutes the cache is alive");
    assert_eq!(missed(custom, minutes(37)), Some(CacheMiss::Expired));
    // Asked 36 minutes of a provider with 5m and 1h: the policy models give is the hour.
    let (_dir, models) = built("36m", None);
    let policy = models.cache_policy(Role::Orchestrator);
    assert_eq!(missed(policy, minutes(50)), Some(CacheMiss::Other), "inside the hour in use");
    assert_eq!(missed(policy, minutes(61)), Some(CacheMiss::Expired));
}

/// A provider that queues a notice when asked, as a wire does, and gives it once.
struct Noting {
    inner: ScriptedProvider,
    notes: Mutex<Vec<String>>,
}

impl Provider for Noting {
    fn id(&self) -> &str {
        "noting"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        let mut notes = self.notes.lock().unwrap();
        if notes.is_empty() && self.inner.requests().is_empty() {
            notes.push(NOTICE.into());
        }
        drop(notes);
        self.inner.stream(req)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        self.inner.list_models()
    }

    fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut *self.notes.lock().unwrap())
    }
}

#[tokio::test]
async fn the_notice_reaches_the_conversation_once() {
    let env = Env::new();
    kit::configure(&env.home(), "auto", "", None);
    let provider = Noting { inner: ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]), notes: Mutex::new(Vec::new()) };
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(provider), kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let first = run_turn(&mut front, "go").await;
    let second = run_turn(&mut front, "again").await;
    finish(front, handle).await;
    let said = |events: &[Event]| {
        events.iter().filter(|e| matches!(e, Event::Text { kind: TextKind::Finding, text, .. } if text == NOTICE)).count()
    };
    assert_eq!(said(&first) + said(&second), 1, "shown once as a finding: {first:?} {second:?}");
}
