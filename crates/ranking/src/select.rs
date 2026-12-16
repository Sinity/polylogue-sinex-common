//! Next-set selection: which items a judge should compare next.
//!
//! A proposal lists its chosen items as `Choice`s: an item and why it was
//! chosen. Every rule first chooses the items that no judgment in the fit's judge set names
//! yet, in the rule's own order, so an uncompared item appears in the
//! first proposal. Once any candidate has been compared, one place is kept
//! for a compared item, so a proposal takes `min(k − 1, uncompared)` of them
//! and judging it joins the new items to the judged ones instead of starting
//! a separate component; before any comparison it takes `min(k, uncompared)`.
//! The rule then chooses the rest from the compared items:
//!
//! - `Information`: the pair with the largest expected reduction in the
//!   variance of its score difference, then greedily the item whose summed
//!   reduction against the items chosen so far is largest. The reduction for a pair
//!   with difference variance `v` and fitted win probability `p` is
//!   `v² q / (1 + v q)` with `q = p (1 − p)`, the drop in variance from one
//!   more Plackett–Luce comparison of the pair. Covariances are ignored: the
//!   variance of each difference is the sum of the two items' variances. This
//!   is the active-sampling criterion of Chen et al. (2013), approximated.
//! - `Random { seed }`: a seeded shuffle (SplitMix64, Fisher–Yates), so the
//!   same seed gives the same proposal.
//! - `UncomparedFirst`: the nearest scores to an anchor, the first uncompared
//!   item or, when none is uncompared, the least-supported item.

use crate::fit::{Fit, FitItem};
use crate::judgment::RankError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Serialized as `{"kind": "information"}`, `{"kind": "random", "seed": 7}`
/// or `{"kind": "uncompared-first"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SelectionRule {
    Information,
    Random { seed: u64 },
    UncomparedFirst,
}

/// Serialized as `{"kind": "uncompared"}`, `{"kind": "information",
/// "reduction": 0.25}`, `{"kind": "random"}`, `{"kind": "anchor"}` or
/// `{"kind": "nearest-score", "anchor": "a"}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ChoiceReason {
    /// No judgment in the judge set names this item yet.
    Uncompared,
    /// Chosen for its expected reduction, summed over the items chosen before
    /// it (the first item of a pair carries the pair's reduction).
    Information {
        reduction: f64,
    },
    Random,
    /// Anchors the set when nothing is uncompared: the least-supported item.
    Anchor,
    /// Among the nearest scores to the anchor.
    NearestScore {
        anchor: String,
    },
}

/// One chosen item of a proposal and the reason it was chosen.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Choice {
    pub item: String,
    pub why: ChoiceReason,
}

/// A proposed set, chosen items in selection order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Proposal {
    pub rule: SelectionRule,
    pub choices: Vec<Choice>,
}

/// Proposes `size` items from `candidates`, which must all be in `fit`.
pub fn next_set(
    fit: &Fit,
    candidates: &[String],
    size: usize,
    rule: SelectionRule,
) -> Result<Proposal, RankError> {
    if size < 2 {
        return Err(RankError::SetBelowTwo { size });
    }
    let by_id: BTreeMap<&str, &FitItem> = fit
        .items
        .iter()
        .map(|item| (item.item.as_str(), item))
        .collect();
    let distinct: BTreeSet<&str> = candidates.iter().map(String::as_str).collect();
    let mut pool: Vec<&FitItem> = Vec::with_capacity(distinct.len());
    for id in distinct {
        pool.push(
            by_id
                .get(id)
                .copied()
                .ok_or_else(|| RankError::UnknownItem {
                    item: id.to_owned(),
                })?,
        );
    }
    if pool.len() < size {
        return Err(RankError::TooFewCandidates {
            wanted: size,
            available: pool.len(),
        });
    }
    let choices = match rule {
        SelectionRule::Information => information(&pool, size),
        SelectionRule::Random { seed } => random(&pool, size, seed),
        SelectionRule::UncomparedFirst => uncompared_first(&pool, size),
    };
    Ok(Proposal { rule, choices })
}

fn uncompared<'a>(pool: &[&'a FitItem]) -> Vec<&'a FitItem> {
    pool.iter()
        .copied()
        .filter(|item| item.support == 0)
        .collect()
}

/// How many uncompared items a proposal of `size` takes: all but one place
/// once a compared item exists, so the proposal links to the judged items.
fn uncompared_places(pool: &[&FitItem], size: usize) -> usize {
    if pool.iter().any(|item| item.support > 0) {
        size - 1
    } else {
        size
    }
}

fn information(pool: &[&FitItem], size: usize) -> Vec<Choice> {
    let mut chosen: Vec<(usize, ChoiceReason)> = Vec::with_capacity(size);
    let places = uncompared_places(pool, size);
    // Uncompared items are only ever chosen in this first pass.
    let mut taken: Vec<bool> = pool.iter().map(|item| item.support == 0).collect();
    for (index, item) in pool.iter().enumerate() {
        if chosen.len() == places {
            break;
        }
        if item.support == 0 {
            chosen.push((index, ChoiceReason::Uncompared));
        }
    }
    if chosen.is_empty() {
        let mut best: Option<(usize, usize, f64)> = None;
        for left in 0..pool.len() {
            for right in left + 1..pool.len() {
                let reduction = reduction(pool[left], pool[right]);
                if best.is_none_or(|(_, _, value)| reduction > value) {
                    best = Some((left, right, reduction));
                }
            }
        }
        if let Some((left, right, value)) = best {
            taken[left] = true;
            taken[right] = true;
            chosen.push((left, ChoiceReason::Information { reduction: value }));
            chosen.push((right, ChoiceReason::Information { reduction: value }));
        }
    }
    let mut accumulated = vec![0.0f64; pool.len()];
    for (index, item) in pool.iter().enumerate() {
        accumulated[index] = chosen
            .iter()
            .map(|(choice, _)| reduction(item, pool[*choice]))
            .sum();
    }
    while chosen.len() < size {
        let mut best: Option<usize> = None;
        for index in 0..pool.len() {
            if !taken[index] && best.is_none_or(|current| accumulated[index] > accumulated[current])
            {
                best = Some(index);
            }
        }
        let Some(next) = best else { break };
        taken[next] = true;
        chosen.push((
            next,
            ChoiceReason::Information {
                reduction: accumulated[next],
            },
        ));
        for index in 0..pool.len() {
            accumulated[index] += reduction(pool[index], pool[next]);
        }
    }
    chosen
        .into_iter()
        .map(|(index, why)| Choice {
            item: pool[index].item.clone(),
            why,
        })
        .collect()
}

fn random(pool: &[&FitItem], size: usize, seed: u64) -> Vec<Choice> {
    let mut rng = SplitMix64(seed);
    let mut order: Vec<&FitItem> = pool.to_vec();
    for index in (1..order.len()).rev() {
        order.swap(index, rng.below(index + 1));
    }
    let mut choices: Vec<Choice> = Vec::with_capacity(size);
    for item in order
        .iter()
        .filter(|item| item.support == 0)
        .take(uncompared_places(pool, size))
    {
        choices.push(Choice {
            item: item.item.clone(),
            why: ChoiceReason::Uncompared,
        });
    }
    for item in order.iter().filter(|item| item.support > 0) {
        if choices.len() == size {
            break;
        }
        choices.push(Choice {
            item: item.item.clone(),
            why: ChoiceReason::Random,
        });
    }
    choices
}

fn uncompared_first(pool: &[&FitItem], size: usize) -> Vec<Choice> {
    let unseen = uncompared(pool);
    let mut choices: Vec<Choice> = unseen
        .iter()
        .take(uncompared_places(pool, size))
        .map(|item| Choice {
            item: item.item.clone(),
            why: ChoiceReason::Uncompared,
        })
        .collect();
    if choices.len() == size {
        return choices;
    }
    let anchor: &FitItem = match unseen.first() {
        Some(item) => item,
        None => {
            let least = pool
                .iter()
                .copied()
                .min_by(|left, right| {
                    left.support
                        .cmp(&right.support)
                        .then_with(|| left.item.cmp(&right.item))
                })
                .expect("pool holds at least two items");
            choices.push(Choice {
                item: least.item.clone(),
                why: ChoiceReason::Anchor,
            });
            least
        }
    };
    let mut neighbours: Vec<&FitItem> = pool
        .iter()
        .copied()
        .filter(|item| item.support > 0 && !choices.iter().any(|choice| choice.item == item.item))
        .collect();
    neighbours.sort_by(|left, right| {
        let distance = |item: &FitItem| (item.score - anchor.score).abs();
        distance(left)
            .total_cmp(&distance(right))
            .then_with(|| left.item.cmp(&right.item))
    });
    for item in neighbours.into_iter().take(size - choices.len()) {
        choices.push(Choice {
            item: item.item.clone(),
            why: ChoiceReason::NearestScore {
                anchor: anchor.item.clone(),
            },
        });
    }
    choices
}

/// Expected reduction in the variance of the score difference of two items
/// from one more comparison, at the fitted win probability.
fn reduction(left: &FitItem, right: &FitItem) -> f64 {
    let variance = left.variance + right.variance;
    let probability = 1.0 / (1.0 + (right.score - left.score).exp());
    let information = probability * (1.0 - probability);
    variance * variance * information / (1.0 + variance * information)
}

/// SplitMix64: a small, fixed generator, so a seed names one proposal.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    /// A value in `0..bound`, by multiplicative mapping of the high bits.
    fn below(&mut self, bound: usize) -> usize {
        ((u128::from(self.next_u64()) * bound as u128) >> 64) as usize
    }
}
