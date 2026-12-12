use super::*;
use crate::catalog::Function;

#[test]
fn function_lookup_folds_case_and_refuses_case_collisions() {
    let mut catalog = Catalog::new("rows");
    assert_eq!(catalog.function("DAY").unwrap().unwrap().name, "day");
    assert!(catalog.function("custom").unwrap().is_none());
    catalog.functions.push(Function {
        name: "Day".into(),
        arguments: 1,
        result: FieldKind::Text,
        help: String::new(),
    });
    assert_eq!(
        catalog.function("day").unwrap_err().kind,
        ErrorKind::Ambiguous
    );
}

#[test]
fn near_misses_are_ordered_and_short_words_never_match() {
    let names = ["sort", "short", "sorts"];
    assert_eq!(closest("srot", names.into_iter()), ["sort"]);
    assert!(closest("srt", names.into_iter()).is_empty());
}

#[test]
fn near_misses_keep_unicode_expansions_ties_and_edit_limits() {
    // U+0130 lowercases to two scalars. Apply the threshold to the input
    // spelling and compare the full lowercase forms.
    let names = [
        "i\u{307}abx",
        "iabç",
        "i\u{307}abç",
        "iabç",
        "i\u{307}açb",
        "iabx",
    ];
    assert_eq!(
        closest("İABÇ", names.into_iter()),
        ["i\u{307}abç", "iabç", "i\u{307}abx", "i\u{307}açb"]
    );
    let names = [
        "αδβγζη",
        "αβγδεζηθι",
        "αβγδε",
        "βαγδεηζ",
        "αβγδ",
        "αβγδεζηθικ",
    ];
    assert_eq!(
        closest("αβγδεζη", names.into_iter()),
        ["αβγδε", "αβγδεζηθι", "βαγδεηζ"]
    );
}
