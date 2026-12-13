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
    let text = "a Cat sat\ncatalog and cat_name\nthe OLD THING.\n(cat)\n";
    let lines: Vec<usize> = scan("f", text, &entries()).iter().map(|f| f.line).collect();
    assert_eq!(lines, vec![1, 3, 4]);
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
