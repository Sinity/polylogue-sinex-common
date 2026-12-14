//! What each step of a line did, in the wire vocabulary both products
//! answer a line with. The reply type is the product's; the statuses, the
//! undo lines and the rule that turns the reports into an outcome are shared.
use crate::{Failure, Outcome};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One step's verb, its own request ID (which a retried line repeats) and
/// what came of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepReport<R> {
    pub verb: String,
    /// The step's own request ID, which a retried line repeats
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub outcome: StepOutcome<R>,
}

/// What came of one step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StepOutcome<R> {
    /// The step completed.
    Done {
        reply: R,
        /// The lines that take the step's writes back, one per request
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        undo: Vec<String>,
    },
    /// The step failed and kept no effects.
    Failed { error: Failure },
    /// The step failed after part of it took effect: `reply` is that part.
    StoppedEarly {
        error: Failure,
        reply: R,
        /// The lines that take the completed part back
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        undo: Vec<String>,
    },
    /// An earlier step failed.
    NotRun,
    /// A dry run: what the step would do, and the refusal it would meet.
    WouldDo {
        would: String,
        #[serde(default)]
        refusal: Option<Failure>,
    },
}

impl<R> StepOutcome<R> {
    /// The failure that stopped this step.
    pub fn failure(&self) -> Option<&Failure> {
        match self {
            Self::Failed { error } | Self::StoppedEarly { error, .. } => Some(error),
            Self::Done { .. } | Self::NotRun | Self::WouldDo { .. } => None,
        }
    }
    /// The step's effects, all or part, were kept.
    pub fn committed(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::StoppedEarly { .. })
    }
    /// The lines that take this step's kept writes back.
    pub fn undo(&self) -> &[String] {
        match self {
            Self::Done { undo, .. } | Self::StoppedEarly { undo, .. } => undo,
            Self::Failed { .. } | Self::NotRun | Self::WouldDo { .. } => &[],
        }
    }
}

impl<R> StepReport<R> {
    /// A step skipped because an earlier one failed.
    pub fn not_run(verb: impl Into<String>) -> Self {
        Self {
            verb: verb.into(),
            request_id: None,
            outcome: StepOutcome::NotRun,
        }
    }
}

/// The failure that stopped a line: its first failed step's.
pub fn steps_failure<R>(reports: &[StepReport<R>]) -> Option<&Failure> {
    reports.iter().find_map(|report| report.outcome.failure())
}

/// The outcome of a line whose `value` holds `reports`.
///
/// `merged` is the outcome the completed steps merged to (`Ok`, `Empty` or
/// `Degraded` with what is missing); `line_failure` is a failure of the line
/// itself after its steps, such as an undelivered report. The first failed
/// step decides first, then `line_failure`, then `merged`. A failure after
/// committed steps, or in a step that stopped early, is `ErrorAfter`: the
/// value travels beside the failure, so the completed steps' replies and
/// undo lines reach the caller. A failure before anything took effect is a
/// plain `Error`. An error `merged` is returned as it is.
pub fn steps_outcome<R, V>(
    reports: &[StepReport<R>],
    merged: Outcome<()>,
    line_failure: Option<Failure>,
    value: V,
) -> Outcome<V> {
    let failed = reports
        .iter()
        .position(|report| report.outcome.failure().is_some());
    let (error, before) = match (failed, line_failure) {
        (Some(failed), _) => (
            reports[failed]
                .outcome
                .failure()
                .expect("found a failure")
                .clone(),
            &reports[..=failed],
        ),
        (None, Some(error)) => (error, reports),
        (None, None) => return merged.map(|()| value),
    };
    if before.iter().any(|report| report.outcome.committed()) {
        Outcome::ErrorAfter { value, error }
    } else {
        Outcome::Error(error)
    }
}
