//! The comparison of two answers of one relation. `| diff` and the signals
//! watch evaluator both use it, so a watch report and a diff always agree.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The field `| diff` names a changed row's changed fields in: their names in
/// alphabetical order, separated by `, `; unknown for other rows.
pub const CHANGED_FIELDS: &str = "changed_fields";
/// The fields `| diff` gives its rows. It does not compare them when its
/// operands are themselves results of `diff`.
pub const FIELDS: [&str; 4] = ["change", CHANGED_FIELDS, "old_rank", "new_rank"];

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// In the after answer only.
    Joined,
    /// In the before answer only.
    Left,
    /// In both, with other values, at whatever rank.
    Changed,
    /// In both with the same values, at a different rank.
    Moved,
}
impl ChangeKind {
    /// The closed set `| diff` writes to its `change` field.
    pub const NAMES: [&'static str; 4] = ["joined", "left", "changed", "moved"];
    pub const fn name(self) -> &'static str {
        match self {
            Self::Joined => "joined",
            Self::Left => "left",
            Self::Changed => "changed",
            Self::Moved => "moved",
        }
    }
}
/// One changed row. Ranks are 1-based positions in each answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change<K> {
    pub key: K,
    pub kind: ChangeKind,
    pub old_rank: Option<usize>,
    pub new_rank: Option<usize>,
}
/// Compare two answers given as row identities in rank order, each listed
/// once. Joined and moved rows come in the after answer's order, then the
/// rows that left, in the before answer's order. Unchanged rows are omitted.
/// Identities say nothing of a row's values, so no row is `Changed` here.
pub fn changes<K: Ord + Clone>(before: &[K], after: &[K]) -> Vec<Change<K>> {
    changes_with(before, after, |_| false)
}
/// [`changes`] of answers whose rows have values: `differs` says whether a
/// row that is in both has other values in the after answer.
pub fn changes_with<K: Ord + Clone>(
    before: &[K],
    after: &[K],
    differs: impl Fn(&K) -> bool,
) -> Vec<Change<K>> {
    let old: BTreeMap<&K, usize> = before.iter().enumerate().map(|(i, k)| (k, i)).collect();
    let new: BTreeMap<&K, usize> = after.iter().enumerate().map(|(i, k)| (k, i)).collect();
    let mut out = Vec::new();
    for (rank, key) in after.iter().enumerate() {
        match old.get(key) {
            None => out.push(Change {
                key: key.clone(),
                kind: ChangeKind::Joined,
                old_rank: None,
                new_rank: Some(rank + 1),
            }),
            Some(&previous) if differs(key) => out.push(Change {
                key: key.clone(),
                kind: ChangeKind::Changed,
                old_rank: Some(previous + 1),
                new_rank: Some(rank + 1),
            }),
            Some(&previous) if previous != rank => out.push(Change {
                key: key.clone(),
                kind: ChangeKind::Moved,
                old_rank: Some(previous + 1),
                new_rank: Some(rank + 1),
            }),
            Some(_) => {}
        }
    }
    for (rank, key) in before.iter().enumerate() {
        if !new.contains_key(key) {
            out.push(Change {
                key: key.clone(),
                kind: ChangeKind::Left,
                old_rank: Some(rank + 1),
                new_rank: None,
            });
        }
    }
    out
}
/// The first `k` rows of an answer, for top-k comparisons.
pub fn top<K>(answer: &[K], k: usize) -> &[K] {
    &answer[..answer.len().min(k)]
}
/// Whether any row joined or left.
pub fn membership_changed<K>(changes: &[Change<K>]) -> bool {
    changes
        .iter()
        .any(|change| matches!(change.kind, ChangeKind::Joined | ChangeKind::Left))
}
