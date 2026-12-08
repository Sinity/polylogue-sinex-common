//! `#[devkit::test]` creates each parameter through `devkit::Fixture`.
use devkit::Fixture;
use std::sync::atomic::{AtomicUsize, Ordering};

static CREATED: AtomicUsize = AtomicUsize::new(0);

/// Numbers its values in creation order.
struct Counted(usize);

impl Fixture for Counted {
    fn create() -> Result<Self, String> {
        Ok(Counted(CREATED.fetch_add(1, Ordering::SeqCst) + 1))
    }
}

struct Unavailable;

impl Fixture for Unavailable {
    fn create() -> Result<Self, String> {
        Err("no server".into())
    }
}

#[devkit::test]
fn fixtures_are_created_in_parameter_order(first: Counted, second: Counted) {
    assert!(first.0 < second.0);
}

/// Counts its own creations, so a test that takes it sees exactly one.
macro_rules! created_once {
    ($name:ident, $created:ident) => {
        static $created: AtomicUsize = AtomicUsize::new(0);
        struct $name(usize);
        impl Fixture for $name {
            fn create() -> Result<Self, String> {
                Ok($name($created.fetch_add(1, Ordering::SeqCst) + 1))
            }
        }
    };
}
created_once!(OnceForResult, CREATED_FOR_RESULT);
created_once!(OnceForAsync, CREATED_FOR_ASYNC);

#[devkit::test]
fn a_test_with_fixtures_can_return_a_result(once: OnceForResult) -> Result<(), String> {
    if once.0 == 1 {
        Ok(())
    } else {
        Err(format!("the fixture was created {} times", once.0))
    }
}

#[devkit::test(timeout = "5s")]
async fn an_async_test_gets_its_fixtures(once: OnceForAsync) {
    tokio::task::yield_now().await;
    assert_eq!(once.0, 1, "the fixture is created once, before the body");
}

#[devkit::test]
#[should_panic(expected = "fixture Unavailable: no server")]
fn a_fixture_that_cannot_be_created_fails_the_test(_unavailable: Unavailable) {}
