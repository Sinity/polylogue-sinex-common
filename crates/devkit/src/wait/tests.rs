use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[test]
fn until_returns_once_another_thread_sets_the_state() {
    let set = Arc::new(AtomicBool::new(false));
    let setter = Arc::clone(&set);
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        setter.store(true, Ordering::Release);
    });
    until("the flag", || set.load(Ordering::Acquire));
    thread.join().unwrap();
}

#[test]
#[should_panic(expected = "timed out waiting for nothing")]
fn until_fails_at_the_deadline() {
    until_within("nothing", Duration::from_millis(30), || false);
}

#[test]
fn a_scale_is_positive_finite_and_bounded() {
    assert_eq!(scale("2"), Some(2.0));
    assert_eq!(scale(" 0.5 "), Some(0.5));
    assert_eq!(scale("1e300"), Some(MAX_SCALE));
    assert!(Duration::from_secs(30).mul_f64(scale("1e300").unwrap()) > Duration::ZERO);
    for invalid in ["", "fast", "0", "-1", "inf", "NaN"] {
        assert_eq!(scale(invalid), None, "{invalid}");
    }
}
