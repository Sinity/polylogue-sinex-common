//! What each step of a line did, in the wire vocabulary both products
//! answer a line with. The reply type is the product's; the statuses and the
//! undo lines are shared.
use crate::Failure;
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
