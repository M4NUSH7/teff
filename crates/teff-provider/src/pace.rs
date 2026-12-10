//! Per-provider request pacing under a known requests-per-minute limit (unit 25).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::time::Instant;

#[derive(Default)]
struct Pacer {
    rpm: Option<u32>,
    last: Arc<tokio::sync::Mutex<Option<Instant>>>,
}

fn pacers() -> &'static Mutex<HashMap<String, Pacer>> {
    static PACERS: OnceLock<Mutex<HashMap<String, Pacer>>> = OnceLock::new();
    PACERS.get_or_init(Mutex::default)
}

pub(crate) fn configure(provider: &str, rpm: Option<u32>) {
    pacers()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(provider.to_string())
        .or_default()
        .rpm = rpm;
}

pub(crate) async fn wait_configured(provider: &str) {
    let rpm = pacers()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(provider)
        .and_then(|p| p.rpm);
    wait(provider, rpm).await;
}

// [SOT:provider:pace] Request starts share a per-provider clock; cancelled waits record nothing.
pub async fn wait(provider: &str, rpm: Option<u32>) {
    let Some(rpm) = rpm.filter(|rpm| *rpm > 0) else {
        return;
    };
    let last = pacers()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(provider.to_string())
        .or_default()
        .last
        .clone();
    let mut last = last.lock().await;
    if let Some(start) = *last {
        let due = start + Duration::from_secs_f64(60.0 / f64::from(rpm));
        tokio::time::sleep(due.saturating_duration_since(Instant::now())).await;
    }
    *last = Some(Instant::now());
}
