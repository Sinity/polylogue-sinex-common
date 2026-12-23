//! Ranking: one reciprocal-rank fusion of every ranked list a query has.
//!
//! A row's score is the sum, over the lists that rank it, of 1/(K + rank)
//! (Cormack, Clarke and Büttcher 2009). Ties go to the more recent row, then
//! to the smaller identity. Ranking orders rows and never adds or removes one:
//! rows no list ranks are the caller's, after the ranked rows.
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// The fusion constant, shown in explanations; not a setting.
pub const K: usize = 60;

/// One list entry: a row identity and its recency (larger is more recent).
/// A row's recency is a property of the row, the same in every list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<T> {
    pub key: T,
    pub recency: Option<i64>,
}
/// Where one list placed a row; ranks are 1-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contribution {
    pub list: usize,
    pub rank: usize,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Fused<T> {
    pub key: T,
    pub score: f64,
    pub recency: Option<i64>,
    pub contributions: Vec<Contribution>,
}
/// A row's score from its contributions, in `f64`, summed largest
/// contribution first. The order is part of the definition: two rows with the
/// same ranks in different lists get bit-identical scores and fall to the
/// tie-breaks, and every caller computes the identical value.
pub fn score(contributions: &[Contribution]) -> f64 {
    let mut ranks: Vec<usize> = contributions.iter().map(|c| c.rank).collect();
    ranks.sort_unstable();
    ranks.iter().map(|rank| 1.0 / (K + rank) as f64).sum()
}
/// The fused order: score descending, then recency descending (unknown
/// last), then identity ascending.
pub fn order<T: Ord>(a: &Fused<T>, b: &Fused<T>) -> Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| match (a.recency, b.recency) {
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| a.key.cmp(&b.key))
}
/// Fuse complete lists: every row any list ranks, best first. A key repeated
/// within one list counts at its first position.
pub fn fuse<T: Ord + Clone>(lists: Vec<Vec<Entry<T>>>) -> Vec<Fused<T>> {
    let mut rows: BTreeMap<T, (Option<i64>, Vec<Contribution>)> = BTreeMap::new();
    for (list, entries) in lists.into_iter().enumerate() {
        let mut seen = BTreeSet::new();
        for (index, entry) in entries.into_iter().enumerate() {
            if !seen.insert(entry.key.clone()) {
                continue;
            }
            let row = rows.entry(entry.key).or_insert((None, Vec::new()));
            row.0 = row.0.max(entry.recency);
            row.1.push(Contribution {
                list,
                rank: index + 1,
            });
        }
    }
    let mut fused: Vec<_> = rows
        .into_iter()
        .map(|(key, (recency, contributions))| Fused {
            score: score(&contributions),
            key,
            recency,
            contributions,
        })
        .collect();
    fused.sort_by(order);
    fused
}
