//! A fake clock and a fake `sleep` for the availability and dispatch tests.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;

/// A clock that moves only when a test says so.
#[derive(Clone)]
pub struct FakeClock {
    base: Instant,
    elapsed: Arc<Mutex<Duration>>,
}

impl FakeClock {
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
            elapsed: Arc::new(Mutex::new(Duration::ZERO)),
        }
    }

    pub fn now(&self) -> Instant {
        self.base + *self.elapsed.lock().unwrap()
    }

    pub fn advance(&self, by: Duration) {
        *self.elapsed.lock().unwrap() += by;
    }

    /// A `now` closure for `run_on_lane`.
    pub fn now_fn(&self) -> impl Fn() -> Instant + Send + Sync + 'static {
        let clock = self.clone();
        move || clock.now()
    }
}

/// A `sleep` that returns at once, moves the clock when it has one, and records each wait.
#[derive(Clone)]
pub struct FakeSleep {
    waits: Arc<Mutex<Vec<Duration>>>,
    clock: Option<FakeClock>,
}

impl FakeSleep {
    pub fn new() -> Self {
        Self {
            waits: Arc::new(Mutex::new(Vec::new())),
            clock: None,
        }
    }

    pub fn with_clock(clock: &FakeClock) -> Self {
        Self {
            waits: Arc::new(Mutex::new(Vec::new())),
            clock: Some(clock.clone()),
        }
    }

    /// The value for `DispatchCfg::sleep`.
    pub fn sleep_fn(&self) -> Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync> {
        let this = self.clone();
        Arc::new(move |d| {
            this.waits.lock().unwrap().push(d);
            if let Some(clock) = &this.clock {
                clock.advance(d);
            }
            Box::pin(async {})
        })
    }

    /// Every wait asked for, in order.
    pub fn waits(&self) -> Vec<Duration> {
        self.waits.lock().unwrap().clone()
    }
}
