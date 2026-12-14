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
fn near_misses_keep_the_nearest_and_short_words_need_one_match() {
    let names = ["sort", "short", "sorts"];
    assert_eq!(closest("srot", names.into_iter()), ["sort"]);
    // A name two mistakes away does not join one a single mistake away.
    let fields = ["output_tokens", "input_tokens", "outputs"];
    assert_eq!(
        closest("ouput_tokens", fields.into_iter()),
        ["output_tokens"]
    );
    // A short word gets the only name one mistake away, and nothing when
    // several are.
    assert_eq!(closest("srt", names.into_iter()), ["sort"]);
    let fields = ["cwd", "repo", "cost", "title"];
    for (typed, name) in [("cdw", "cwd"), ("rpo", "repo"), ("cst", "cost")] {
        assert_eq!(closest(typed, fields.into_iter()), [name]);
    }
    assert!(closest("srt", ["sort", "sat"].into_iter()).is_empty());
    assert!(closest("s", ["sort", "a"].into_iter()).is_empty());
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
    assert_eq!(closest("İABÇ", names.into_iter()), ["i\u{307}abç"]);
    assert_eq!(closest("İABX", names.into_iter()), ["i\u{307}abx"]);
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
