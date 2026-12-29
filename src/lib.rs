//! RAFK: keeps a Roblox session alive while you're away.
//! A library so that the tests and `examples/live.rs` can drive the real thing.

#[macro_use] // first: the modules below use its macros
pub mod journal;

pub mod actions;
pub mod app;
pub mod config;
pub mod dashboard;
pub mod hotkey;
pub mod logwatch;
pub mod notify;
pub mod roblox;
pub mod scheduler;

// One backend per OS, all offering the same functions. Window ids are opaque
// numbers, 0 meaning "no window".
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
pub mod sys;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
pub mod sys;
#[cfg(windows)]
#[path = "windows.rs"]
pub mod sys;

#[cfg(windows)]
pub mod tray;
#[cfg(unix)]
mod unix;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Seconds on a clock that never jumps. The origin means nothing, and times before it are negative.
pub fn now() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

pub fn sleep(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

/// 0.0 to 1.0
pub fn random() -> f64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    RandomState::new().build_hasher().finish() as f64 / u64::MAX as f64
}

/// Locks even if another thread panicked while holding it: RAFK keeps running.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
