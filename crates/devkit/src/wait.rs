//! Waiting in tests for a state another thread, task or process reaches.
//!
//! Every wait shares one deadline, [`deadline`]: 30 seconds, multiplied by
//! `DEVKIT_WAIT_SCALE` when set (a slow or loaded machine sets it once for
//! the whole run instead of each test choosing its own limit). A wait that
//! passes it panics naming what it waited for.

use std::time::{Duration, Instant};

/// How long one wait may take before it fails the test.
pub fn deadline() -> Duration {
    let scale = std::env::var("DEVKIT_WAIT_SCALE")
        .ok()
        .and_then(|scale| scale.parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0);
    Duration::from_secs(30).mul_f64(scale)
}

/// How often a wait asks again.
const POLL: Duration = Duration::from_millis(5);

/// Blocks until `ready` holds, panicking with `what` after [`deadline`].
pub fn until(what: &str, ready: impl FnMut() -> bool) {
    until_within(what, deadline(), ready);
}

fn until_within(what: &str, within: Duration, mut ready: impl FnMut() -> bool) {
    let limit = Instant::now() + within;
    while !ready() {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

/// [`until`] for async tests: awaits `ready` and sleeps on the tokio timer
/// between attempts, so the runtime keeps driving other tasks.
#[cfg(feature = "tokio")]
pub async fn until_async<F>(what: &str, mut ready: impl FnMut() -> F)
where
    F: std::future::Future<Output = bool>,
{
    let limit = Instant::now() + deadline();
    while !ready().await {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests;
