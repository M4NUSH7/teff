//! The terminal is restored when the shell panics.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicUsize, Ordering};

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::tui::Guard;

/// The panic hook is process-global: tests that install it run one at a time.
static HOOK: Mutex<()> = Mutex::new(());

fn hook_lock() -> MutexGuard<'static, ()> {
    HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn a_panic_restores_the_terminal_through_the_hook_and_the_drop() {
    let _hook = hook_lock();
    let restored = Arc::new(AtomicUsize::new(0));
    let counter = restored.clone();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _guard = Guard::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        panic!("render failed");
    }));
    assert!(result.is_err());
    // once from the panic hook (the only path when panics abort), once from the drop
    assert_eq!(restored.load(Ordering::SeqCst), 2);
}

#[test]
fn a_guard_restores_once_when_nothing_panics() {
    let _hook = hook_lock();
    let restored = Arc::new(AtomicUsize::new(0));
    let counter = restored.clone();
    drop(Guard::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(restored.load(Ordering::SeqCst), 1);
}

#[test]
fn a_panicking_render_under_a_test_backend_is_covered_by_the_guard() {
    let _hook = hook_lock();
    let restored = Arc::new(AtomicUsize::new(0));
    let counter = restored.clone();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _guard = Guard::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal
            .draw(|_| panic!("a widget panicked while drawing"))
            .unwrap();
    }));
    assert!(result.is_err());
    assert!(restored.load(Ordering::SeqCst) >= 1);
}
