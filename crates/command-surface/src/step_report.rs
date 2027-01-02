//! What each step of a line did, in the wire vocabulary both products
//! answer a line with. Products share statuses and can carry
//! undo requests to the client that knows where to run them.
use crate::Failure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One step's verb, its own request ID (which a retried line repeats) and
/// what came of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepReport<R, U = String> {
    pub verb: String,
    /// The step's own request ID, which a retried line repeats
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub outcome: StepOutcome<R, U>,
}

/// What came of one step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
#[serde(bound(deserialize = "R: Deserialize<'de>, U: Deserialize<'de>"))]
pub enum StepOutcome<R, U = String> {
    /// The step completed.
    Done {
        reply: R,
        /// The actions that take the step's writes back, one per request
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        undo: Vec<U>,
    },
    /// The step failed and kept no effects.
    Failed { error: Failure },
    /// The step failed after part of it took effect: `reply` is that part.
    StoppedEarly {
        error: Failure,
        reply: R,
        /// The actions that take the completed part back
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        undo: Vec<U>,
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

impl<R, U> StepReport<R, U> {
    /// A step skipped because an earlier one failed.
    pub fn not_run(verb: impl Into<String>) -> Self {
        Self {
            verb: verb.into(),
            request_id: None,
            outcome: StepOutcome::NotRun,
        }
    }

    /// Project the committed actions without touching the result, failure,
    /// or request identity. Both successful and partial writes have receipts.
    pub fn map_undo<V>(self, render: impl FnMut(U) -> V) -> StepReport<R, V> {
        let outcome = match self.outcome {
            StepOutcome::Done { reply, undo } => StepOutcome::Done {
                reply,
                undo: undo.into_iter().map(render).collect(),
            },
            StepOutcome::StoppedEarly { reply, error, undo } => StepOutcome::StoppedEarly {
                reply,
                error,
                undo: undo.into_iter().map(render).collect(),
            },
            StepOutcome::Failed { error } => StepOutcome::Failed { error },
            StepOutcome::WouldDo { would, refusal } => StepOutcome::WouldDo { would, refusal },
            StepOutcome::NotRun => StepOutcome::NotRun,
        };
        StepReport {
            verb: self.verb,
            request_id: self.request_id,
            outcome,
        }
    }
}
