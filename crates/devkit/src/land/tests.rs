use super::*;

#[test]
fn stages_first_middle_and_full_only_once() {
    assert_eq!(prefixes(1), [vec![0]]);
    assert_eq!(prefixes(2), [vec![0], vec![0, 1]]);
    assert_eq!(prefixes(8), [vec![0], vec![0, 1, 2, 3], (0..8).collect()]);
}
#[test]
fn suspects_are_isolated_and_remainder_keeps_order() {
    assert_eq!(isolation(5, &[1, 3]), [vec![1], vec![3], vec![0, 2, 4]]);
    assert_eq!(isolation(3, &[]), [vec![0], vec![1], vec![2]]);
}

#[test]
fn never_joins_independent_greens_or_blames_a_red_combination() {
    let results: &[(&[usize], bool)] = &[(&[0], true), (&[0, 1], false), (&[1], true)];
    assert_eq!(
        disposition(2, results.iter().copied()),
        (vec![], Some([0].as_slice()))
    );
    let results: &[(&[usize], bool)] = &[(&[0], false), (&[0, 1], true)];
    assert_eq!(
        disposition(2, results.iter().copied()),
        (vec![], Some([0, 1].as_slice()))
    );
}

#[test]
fn a_red_head_is_sent_back_only_with_its_own_evidence() {
    let results: &[(&[usize], bool)] = &[
        (&[0], true),
        (&[0, 1, 2], false),
        (&[1], false),
        (&[0, 2], true),
    ];
    assert_eq!(
        disposition(3, results.iter().copied()),
        (vec![1], Some([0, 2].as_slice()))
    );
}
