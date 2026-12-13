use super::*;

fn entries() -> Vec<Entry> {
    parse("# replaced words\n\ncat -> feline\nold thing -> new thing\n")
        .unwrap()
        .entries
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

#[test]
fn parse_reads_excluded_paths() {
    let list = parse("cat -> feline\nexclude: nix/catalog.json\n").unwrap();
    assert_eq!(list.excluded, vec!["nix/catalog.json".to_string()]);
    assert_eq!(list.entries.len(), 1);
    assert_eq!(
        parse("exclude:  \n").unwrap_err(),
        "line 1: empty excluded path"
    );
}

fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q"]);
    for (path, text) in files {
        let full = dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
        git(&["add", path]);
    }
    dir
}

#[test]
fn check_skips_excluded_files_and_still_checks_the_rest() {
    let dir = repo(&[
        ("words.txt", "cat -> feline\nexclude: gen/names.json\n"),
        ("gen/names.json", "[\"cat\"]\n"),
        ("notes.md", "a feline\n"),
    ]);
    check(dir.path(), "words.txt").unwrap();
    std::fs::write(dir.path().join("notes.md"), "a cat\n").unwrap();
    let error = check(dir.path(), "words.txt").unwrap_err().to_string();
    assert!(error.contains("notes.md:1"), "{error}");
    assert!(!error.contains("gen/names.json"), "{error}");
}

#[test]
fn check_refuses_an_exclusion_for_an_untracked_path() {
    let dir = repo(&[("words.txt", "cat -> feline\nexclude: gone.json\n")]);
    let error = check(dir.path(), "words.txt").unwrap_err().to_string();
    assert!(
        error.contains("excluded path gone.json is not a tracked file"),
        "{error}"
    );
}
