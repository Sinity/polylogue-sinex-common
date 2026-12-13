//! The JSON a product emits for a proposal's rule and reasons.

use ranking::{Choice, ChoiceReason, SelectionRule};
use serde_json::{json, to_value};

#[test]
fn rules_and_reasons_serialize_as_objects_tagged_with_the_request_spelling() {
    for (rule, expected) in [
        (SelectionRule::Information, json!({"kind": "information"})),
        (
            SelectionRule::Random { seed: 7 },
            json!({"kind": "random", "seed": 7}),
        ),
        (
            SelectionRule::UncomparedFirst,
            json!({"kind": "uncompared-first"}),
        ),
    ] {
        assert_eq!(to_value(rule).unwrap(), expected);
    }
    for (reason, expected) in [
        (ChoiceReason::Uncompared, json!({"kind": "uncompared"})),
        (
            ChoiceReason::Information { reduction: 0.25 },
            json!({"kind": "information", "reduction": 0.25}),
        ),
        (ChoiceReason::Random, json!({"kind": "random"})),
        (ChoiceReason::Anchor, json!({"kind": "anchor"})),
        (
            ChoiceReason::NearestScore { anchor: "a".into() },
            json!({"kind": "nearest-score", "anchor": "a"}),
        ),
    ] {
        assert_eq!(to_value(reason).unwrap(), expected);
    }
    let choice = Choice {
        item: "b".into(),
        why: ChoiceReason::Anchor,
    };
    assert_eq!(
        to_value(choice).unwrap(),
        json!({"item": "b", "why": {"kind": "anchor"}})
    );
}
