#[test]
fn caret_marks_the_span_on_its_own_line() {
    let input = "first line\nsessions where λreop:x\nlast";
    let offset = input.find("λreop").unwrap();
    assert_eq!(
        query_language::caret(input, offset, "λreop".len()),
        "sessions where λreop:x\n               ^^^^^"
    );
    assert_eq!(query_language::caret("abc", 3, 0), "abc\n   ^");
    // A position inside a character marks that character.
    assert_eq!(query_language::caret("aλb", 2, 1), "aλb\n ^");
}
