//! Shared watch rules, causal evaluation, the decision function and the host
//! policy, desktop notification state, `follow`, `wait` and `backtest`.
//! Product adapters own query execution, occurrence keys, persistence and
//! their outlets; `signal-delivery` owns platform I/O.
mod calendar;
#[cfg(any(test, feature = "conformance"))]
pub mod conformance;
mod decide;
pub mod evaluator;
mod follow;
mod host;
pub mod notifications;
mod outcome;
mod schema;
pub use calendar::DayCalendar;
pub use decide::*;
pub use evaluator::*;
pub use follow::*;
pub use host::*;
pub use outcome::*;
pub use schema::*;
