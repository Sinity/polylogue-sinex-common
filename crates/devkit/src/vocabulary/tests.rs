use super::*;

fn entries() -> Vec<Entry> {
    parse("# replaced words\n\ncat -> feline\nold thing -> new thing\n").unwrap()
}

#[test]
fn parse_reads_entries_and_refuses_lines_without_arrow() {
    assert_eq!(
        entries(),
        vec![
            Entry {
                word: "cat".into(),
                replacement: "feline".into()
            },
            Entry {
                word: "old thing".into(),
                replacement: "new thing".into()
            },
        ]
    );
    assert_eq!(
        parse("cat\n").unwrap_err(),
        "line 1: expected `word -> replacement`"
    );
}

#[test]
fn scan_matches_whole_words_ignoring_case() {
    let text = "a Cat sat\ncatalog and concat\nthe OLD THING.\n(cat)\n";
    let lines: Vec<usize> = scan("f", text, &entries()).iter().map(|f| f.line).collect();
    assert_eq!(lines, vec![1, 3, 4]);
}

fn lines(text: &str) -> Vec<usize> {
    scan("f", text, &entries()).iter().map(|f| f.line).collect()
}

#[test]
fn scan_splits_snake_kebab_and_digit_identifiers() {
    assert_eq!(
        lines("cat_name\nmy-cat\ncat2\nCAT_ID\ncatalog_id\n"),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn scan_splits_camel_case_identifiers() {
    assert_eq!(
        lines("CatName\nsomeCat\nHTTPCat\nCatalogEntry\nConcat\n"),
        vec![1, 2, 3]
    );
}

#[test]
fn scan_matches_phrases_across_identifier_splits() {
    let text = "old_thing\nOldThing\nold-thing\nold things\nthe old, thing\nbold thing\n";
    assert_eq!(lines(text), vec![1, 2, 3, 5]);
}

#[test]
fn scan_does_not_match_a_longer_word_sharing_the_start() {
    assert_eq!(
        lines("cats chart\nCatsWhy\nCatWhy\nold_thingy\nold_thing_y\n"),
        vec![3, 5]
    );
}

#[test]
fn scan_skips_lines_marked_allowed() {
    let text = "vendor field cat // plain-words: allow\ncat\n";
    let findings = scan("f", text, &entries());
    assert_eq!(
        findings,
        vec![Finding {
            path: "f".into(),
            line: 2,
            word: "cat".into(),
            replacement: "feline".into()
        }]
    );
}
