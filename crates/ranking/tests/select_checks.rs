//! Tests of next-set selection, against the fit's public numbers.

use ranking::{ChoiceReason, Fit, FitOptions, Judgment, RankError, SelectionRule, fit, next_set};

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn fitted(items: &[&str], judgments: &[Judgment]) -> Fit {
    fit(&names(items), judgments, &FitOptions::default()).unwrap()
}

/// The variance a fit reports for an item, read from its interval.
fn variance_from_interval(fit: &Fit, item: &str) -> f64 {
    let (low, high) = fit.item(item).unwrap().interval;
    ((high - low) / (2.0 * 1.959_963_984_540_054)).powi(2)
}

fn pair_reduction(fit: &Fit, left: &str, right: &str) -> f64 {
    let (a, b) = (fit.item(left).unwrap(), fit.item(right).unwrap());
    let variance = variance_from_interval(fit, left) + variance_from_interval(fit, right);
    let probability = 1.0 / (1.0 + (b.score - a.score).exp());
    let information = probability * (1.0 - probability);
    variance * variance * information / (1.0 + variance * information)
}

const ALL_RULES: [SelectionRule; 3] = [
    SelectionRule::Information,
    SelectionRule::Random { seed: 7 },
    SelectionRule::UncomparedFirst,
];

#[test]
fn next_includes_unseen() {
    let items = ["a", "b", "c", "d", "e", "f", "g"];
    for rule in ALL_RULES {
        let mut judgments: Vec<Judgment> = Vec::new();
        let mut proposals = 0;
        let size = 3;
        // The first proposal takes `size` new items, each later one `size - 1`.
        let bound = 1 + (items.len() - size).div_ceil(size - 1);
        loop {
            let current = fitted(&items, &judgments);
            let uncompared: Vec<&str> = items
                .iter()
                .copied()
                .filter(|item| current.item(item).unwrap().support == 0)
                .collect();
            if uncompared.is_empty() {
                break;
            }
            proposals += 1;
            assert!(
                proposals <= bound,
                "{rule:?}: {proposals} proposals for {} items",
                items.len()
            );
            let proposal = next_set(&current, &names(&items), size, rule).unwrap();
            assert_eq!(proposal.choices.len(), size);
            let fresh = proposal
                .choices
                .iter()
                .filter(|choice| uncompared.contains(&choice.item.as_str()))
                .count();
            assert!(
                fresh >= 1.min(uncompared.len()),
                "{rule:?} proposed no uncompared item"
            );
            let mut ordered: Vec<String> = proposal
                .choices
                .iter()
                .map(|choice| choice.item.clone())
                .collect();
            ordered.sort();
            judgments.push(Judgment::ordering("operator", ordered));
        }
        assert!(proposals <= bound);
    }
}

#[test]
fn next_information_max_reduction() {
    let items = ["a", "b", "c", "d", "e"];
    let judgments = vec![
        Judgment::ordering("operator", ["a", "b", "c"]),
        Judgment::ordering("operator", ["d", "a"]),
        Judgment::ordering("operator", ["e", "c", "d"]),
        Judgment::ordering("operator", ["b", "e"]),
    ];
    let current = fitted(&items, &judgments);
    let proposal = next_set(&current, &names(&items), 2, SelectionRule::Information).unwrap();
    let mut best = (f64::NEG_INFINITY, String::new(), String::new());
    for (index, left) in items.iter().enumerate() {
        for right in &items[index + 1..] {
            let reduction = pair_reduction(&current, left, right);
            if reduction > best.0 {
                best = (reduction, (*left).to_owned(), (*right).to_owned());
            }
        }
    }
    let chosen: Vec<&str> = proposal
        .choices
        .iter()
        .map(|choice| choice.item.as_str())
        .collect();
    assert!(chosen.contains(&best.1.as_str()) && chosen.contains(&best.2.as_str()));
    match proposal.choices[0].why {
        ChoiceReason::Information { reduction } => assert!((reduction - best.0).abs() < 1e-9),
        ref other => panic!("expected information choice, got {other:?}"),
    }
}

#[test]
fn next_random_seeded() {
    let items = ["a", "b", "c", "d", "e", "f"];
    let judgments = vec![
        Judgment::ordering("operator", ["a", "b"]),
        Judgment::ordering("operator", ["c", "d"]),
    ];
    let current = fitted(&items, &judgments);
    let first = next_set(
        &current,
        &names(&items),
        3,
        SelectionRule::Random { seed: 11 },
    )
    .unwrap();
    let again = next_set(
        &current,
        &names(&items),
        3,
        SelectionRule::Random { seed: 11 },
    )
    .unwrap();
    assert_eq!(first, again);
    let distinct: std::collections::BTreeSet<String> = (0..20)
        .map(|seed| {
            let proposal =
                next_set(&current, &names(&items), 3, SelectionRule::Random { seed }).unwrap();
            proposal
                .choices
                .iter()
                .map(|choice| choice.item.clone())
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    assert!(distinct.len() > 1);
}

#[test]
fn next_uncompared_nearest() {
    let items = ["a", "b", "c", "d", "u"];
    let judgments = vec![
        Judgment::ordering("operator", ["a", "b", "c", "d"]),
        Judgment::ordering("operator", ["a", "c"]),
    ];
    let current = fitted(&items, &judgments);
    let proposal = next_set(&current, &names(&items), 2, SelectionRule::UncomparedFirst).unwrap();
    assert_eq!(proposal.choices[0].item, "u");
    assert_eq!(proposal.choices[0].why, ChoiceReason::Uncompared);
    let anchor_score = current.item("u").unwrap().score;
    let expected = ["a", "b", "c", "d"]
        .into_iter()
        .min_by(|left, right| {
            let distance = |item: &str| (current.item(item).unwrap().score - anchor_score).abs();
            distance(left)
                .total_cmp(&distance(right))
                .then(left.cmp(right))
        })
        .unwrap();
    assert_eq!(proposal.choices[1].item, expected);
    assert_eq!(
        proposal.choices[1].why,
        ChoiceReason::NearestScore { anchor: "u".into() }
    );
}

#[test]
fn next_refuses_bad_sets() {
    let items = ["a", "b", "c"];
    let current = fitted(&items, &[Judgment::ordering("operator", ["a", "b"])]);
    assert_eq!(
        next_set(&current, &names(&items), 1, SelectionRule::Information),
        Err(RankError::SetBelowTwo { size: 1 })
    );
    assert_eq!(
        next_set(
            &current,
            &names(&["a", "zz"]),
            2,
            SelectionRule::Information
        ),
        Err(RankError::UnknownItem { item: "zz".into() })
    );
    assert_eq!(
        next_set(&current, &names(&["a"]), 2, SelectionRule::Information),
        Err(RankError::TooFewCandidates {
            wanted: 2,
            available: 1
        })
    );
}

#[test]
fn next_keeps_one_component() {
    let items = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    for rule in ALL_RULES {
        for size in [2, 3, 4] {
            let mut judgments: Vec<Judgment> = Vec::new();
            loop {
                let current = fitted(&items, &judgments);
                let uncompared = current
                    .items
                    .iter()
                    .filter(|item| item.support == 0)
                    .count();
                let compared = items.len() - uncompared;
                if uncompared == 0 {
                    break;
                }
                let proposal = next_set(&current, &names(&items), size, rule).unwrap();
                let fresh = proposal
                    .choices
                    .iter()
                    .filter(|choice| current.item(&choice.item).unwrap().support == 0)
                    .count();
                let places = if compared == 0 { size } else { size - 1 };
                assert_eq!(fresh, places.min(uncompared), "{rule:?} k={size}");
                let mut ordered: Vec<String> = proposal
                    .choices
                    .iter()
                    .map(|choice| choice.item.clone())
                    .collect();
                ordered.sort();
                judgments.push(Judgment::ordering("operator", ordered));
            }
            let last = fitted(&items, &judgments);
            let components: std::collections::BTreeSet<usize> =
                last.items.iter().map(|item| item.component).collect();
            assert_eq!(components.len(), 1, "{rule:?} k={size}: {components:?}");
        }
    }
}
