//! Waiting in tests for a state another thread, task or process reaches.
//!
//! Every wait shares one deadline, [`deadline`]: 30 seconds, multiplied by
//! `DEVKIT_WAIT_SCALE` when set (a slow or loaded machine sets it once for
//! the whole run instead of each test choosing its own limit); the same
//! scale stretches each `#[devkit::test(timeout = ..)]`. A wait that
//! passes it panics naming what it waited for.

use std::time::{Duration, Instant};

/// The largest `DEVKIT_WAIT_SCALE` used: a day per wait is already longer
/// than any test runner allows.
const MAX_SCALE: f64 = 2880.0;

/// How long one wait may take before it fails the test. Panics when
/// `DEVKIT_WAIT_SCALE` is set to anything but a positive number, rather than
/// quietly waiting the unscaled time.
pub fn deadline() -> Duration {
    scaled(Duration::from_secs(30))
}

/// `base` multiplied by `DEVKIT_WAIT_SCALE`, as [`deadline`] is; the
/// `timeout` of `#[devkit::test]` is scaled the same way.
pub fn scaled(base: Duration) -> Duration {
    let scale = match std::env::var("DEVKIT_WAIT_SCALE") {
        Err(std::env::VarError::NotPresent) => 1.0,
        Ok(text) => scale(&text)
            .unwrap_or_else(|| panic!("DEVKIT_WAIT_SCALE must be a positive number, not {text:?}")),
        Err(std::env::VarError::NotUnicode(text)) => {
            panic!("DEVKIT_WAIT_SCALE must be a positive number, not {text:?}")
        }
    };
    base.mul_f64(scale)
}

/// A positive finite scale, at most [`MAX_SCALE`]; none for anything else.
fn scale(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .map(|scale| scale.min(MAX_SCALE))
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
