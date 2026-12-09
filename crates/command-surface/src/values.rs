//! Values that may not be plainly measured, in one vocabulary for both
//! products and the web shell: numbers in answers, reading figures and cells.
//! Unknown is never zero: only a state that holds a value has one.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A value with how much of it is known.
/// Missing states carry no value; zero is an ordinary measured value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub enum ValueState<T> {
    /// Measured over everything it covers.
    Value { value: T },
    /// Not known, with an optional recorded reason (`timed out`, `zero denominator` …).
    Unknown {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The source never records this.
    NotRecorded,
    /// Unavailable for the stated reason.
    Unavailable { reason: String },
    /// The value does not apply here.
    NotApplicable,
    /// A lower bound: `unknown` of the things it covers had no value.
    Partial { value: T, unknown: u64 },
    /// Estimated rather than measured.
    Inferred { value: T },
    /// Being computed; shown when it is ready.
    Pending,
    /// Left out of this request's budget; `command` computes it without a deadline.
    Deferred {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    /// Failed to compute, for the stated reason.
    Error { reason: String },
    /// Computed earlier and now stale, with an optional kept value and the reason.
    Stale {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<T>,
        reason: String,
    },
    /// Inherited from an ancestor rather than measured directly.
    Inherited { value: T },
}

impl<T> Default for ValueState<T> {
    fn default() -> Self {
        Self::Unknown { reason: None }
    }
}

impl<T> ValueState<T> {
    pub fn known(value: T) -> Self {
        Self::Value { value }
    }

    pub fn deferred(command: impl Into<String>) -> Self {
        Self::Deferred {
            command: Some(command.into()),
        }
    }

    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value { value }
            | Self::Partial { value, .. }
            | Self::Inferred { value }
            | Self::Inherited { value } => Some(value),
            Self::Stale { value, .. } => value.as_ref(),
            _ => None,
        }
    }

    pub fn is_deferred(&self) -> bool {
        matches!(self, Self::Deferred { .. })
    }

    /// The continuation command that computes a deferred value without a deadline.
    pub fn deferred_command(&self) -> Option<&str> {
        match self {
            Self::Deferred { command } => command.as_deref(),
            _ => None,
        }
    }

    /// The state's name on the wire and in markup (`not_recorded`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Value { .. } => "value",
            Self::Unknown { .. } => "unknown",
            Self::NotRecorded => "not_recorded",
            Self::Unavailable { .. } => "unavailable",
            Self::NotApplicable => "not_applicable",
            Self::Partial { .. } => "partial",
            Self::Inferred { .. } => "inferred",
            Self::Pending => "pending",
            Self::Deferred { .. } => "deferred",
            Self::Error { .. } => "error",
            Self::Stale { .. } => "stale",
            Self::Inherited { .. } => "inherited",
        }
    }

    /// The reason a value is missing, failed, unavailable or stale, when one was given.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unknown { reason } => reason.as_deref(),
            Self::Unavailable { reason } | Self::Error { reason } | Self::Stale { reason, .. } => {
                Some(reason)
            }
            _ => None,
        }
    }

    pub fn map<U>(self, map: impl FnOnce(T) -> U) -> ValueState<U> {
        match self {
            Self::Value { value } => ValueState::Value { value: map(value) },
            Self::Unknown { reason } => ValueState::Unknown { reason },
            Self::NotRecorded => ValueState::NotRecorded,
            Self::Unavailable { reason } => ValueState::Unavailable { reason },
            Self::NotApplicable => ValueState::NotApplicable,
            Self::Partial { value, unknown } => ValueState::Partial {
                value: map(value),
                unknown,
            },
            Self::Inferred { value } => ValueState::Inferred { value: map(value) },
            Self::Pending => ValueState::Pending,
            Self::Deferred { command } => ValueState::Deferred { command },
            Self::Error { reason } => ValueState::Error { reason },
            Self::Stale { value, reason } => ValueState::Stale {
                value: value.map(map),
                reason,
            },
            Self::Inherited { value } => ValueState::Inherited { value: map(value) },
        }
    }
}

impl<T: std::fmt::Display> ValueState<T> {
    /// The plain-text form: `0`, `≥ 3 (2 unknown)`, `≈ 4 (inferred)`,
    /// `↳ 5`, `— unknown (timed out)`, `— not recorded`, `∅ n/a`,
    /// `◷ pending`, `◷ deferred`. No missing state contains a digit of its own.
    pub fn text(&self) -> String {
        match self {
            Self::Value { value } => value.to_string(),
            Self::Partial { value, unknown } => format!("≥ {value} ({unknown} unknown)"),
            Self::Inferred { value } => format!("≈ {value} (inferred)"),
            Self::Inherited { value } => format!("↳ {value}"),
            Self::Stale {
                value: Some(value),
                reason,
            } => format!("stale: {value} ({reason})"),
            Self::Stale {
                value: None,
                reason,
            } => format!("— stale ({reason})"),
            Self::Unknown {
                reason: Some(reason),
            } => format!("— unknown ({reason})"),
            Self::Unknown { reason: None } => "— unknown".into(),
            Self::NotRecorded => "— not recorded".into(),
            Self::Unavailable { reason } => format!("— unavailable ({reason})"),
            Self::NotApplicable => "∅ n/a".into(),
            Self::Pending => "◷ pending".into(),
            Self::Deferred {
                command: Some(command),
            } => format!("◷ deferred ({command})"),
            Self::Deferred { command: None } => "◷ deferred".into(),
            Self::Error { reason } => format!("— error ({reason})"),
        }
    }
}

/// A number an answer reports, with what an agent needs to quote it: its
/// unit, its kind, its state, what it is out of, and the query behind it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Number {
    #[serde(flatten)]
    pub value: ValueState<f64>,
    /// `tokens`, `usd`, `ms`, `sessions` …
    pub unit: String,
    /// The product's kind of the number, such as a money kind
    /// (`api_equivalent`, `billed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denominator: Option<Denominator>,
    /// The query that reproduces the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// What a number is out of: the population it was computed over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Denominator {
    pub count: u64,
    pub unit: String,
    /// The query that lists the population.
    pub query: String,
}

impl Number {
    /// `numerator / denominator`; a zero denominator is unknown, never zero.
    pub fn ratio(numerator: f64, denominator: Denominator, unit: impl Into<String>) -> Self {
        let value = if denominator.count == 0 {
            ValueState::Unknown {
                reason: Some("zero denominator".into()),
            }
        } else {
            ValueState::Value {
                value: numerator / denominator.count as f64,
            }
        };
        Self {
            value,
            unit: unit.into(),
            kind: None,
            denominator: Some(denominator),
            query: None,
        }
    }
}
