use super::*;

fn counterexamples(log: &str) -> String {
    super::counterexamples(log.as_bytes()).unwrap()
}

/// A shortened failed-job log of a Polylogue staging run: nextest prints a
/// proptest failure twice, its input on the lines after the match.
#[test]
fn a_proptest_counterexample_is_quoted_whole_once_without_log_prefixes() {
    let log = include_str!("../../../tests/data/proptest_failure.log");
    let quoted = counterexamples(log);
    assert!(
        quoted.starts_with("minimal failing input: case = (\n    World {\n        inputs: [\n")
    );
    assert!(
        quoted.ends_with("    ],\n    None,\n), events = 2\n"),
        "{quoted}"
    );
    assert_eq!(quoted.matches("minimal failing input").count(), 1);
    assert!(!quoted.contains("successes") && !quoted.contains("UNKNOWN STEP"));
    assert_eq!(quoted.lines().count(), 18);
}

#[test]
fn a_hypothesis_example_is_quoted_and_a_plain_failure_is_not() {
    let line = |text: &str| format!("test\tRun\t2026-01-01T00:00:00.1000000Z {text}\n");
    let hypothesis = [
        "Falsifying example: test_round_trip(",
        "    text='',",
        ")",
        "",
    ]
    .map(line)
    .concat();
    assert_eq!(
        counterexamples(&hypothesis),
        "Falsifying example: test_round_trip(\n    text='',\n)\n"
    );
    assert_eq!(
        counterexamples(&line("error: connection reset by peer")),
        ""
    );
}

#[test]
fn a_long_counterexample_is_cut_at_forty_lines() {
    let mut log = String::from("j\ts\t2026-01-01T00:00:00Z     minimal failing input: v = [\n");
    for n in 0..50 {
        log.push_str(&format!("j\ts\t2026-01-01T00:00:00Z         {n},\n"));
    }
    log.push_str("j\ts\t2026-01-01T00:00:00Z     ]\n");
    let quoted = counterexamples(&log);
    assert_eq!(quoted.lines().count(), 41);
    assert!(quoted.ends_with("    38,\n... 12 more lines\n"), "{quoted}");
}

#[test]
fn failures_from_shards_keep_binary_and_test_and_exclude_flakes() {
    let dir = tempfile::tempdir().unwrap();
    let shard = dir.path().join("junit-2");
    fs::create_dir(&shard).unwrap();
    fs::write(
        shard.join("junit.xml"),
        r#"
        <testsuites tests="3"><testsuite name="reader::archive">
            <testcase name="empty"><flakyFailure/></testcase>
            <testcase name="roundtrip"><failure/></testcase>
            <testcase name="io"><error/></testcase>
        </testsuite></testsuites>"#,
    )
    .unwrap();
    let mut tests = Cases::new();
    read_reports(dir.path(), &mut tests).unwrap();
    assert_eq!(
        tests,
        Cases::from([
            ("reader::archive".into(), "roundtrip".into()),
            ("reader::archive".into(), "io".into()),
        ])
    );
    fs::write(dir.path().join("broken.xml"), "<testsuites>").unwrap();
    assert!(read_reports(dir.path(), &mut tests).is_err());
}

#[test]
fn independent_heads_cover_dependents_and_exact_integration_targets() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| {
        output(Command::new("git").current_dir(root).args(args))
            .unwrap()
            .trim()
            .to_owned()
    };
    let commit = || {
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "change",
        ]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-b", "master"]);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = ['model', 'reader', 'writer']\nresolver = '3'\n",
    )
    .unwrap();
    for package in ["model", "reader", "writer"] {
        let path = root.join(package);
        fs::create_dir_all(path.join("src")).unwrap();
        let deps = if package == "reader" {
            "[dependencies]\nmodel = { path = '../model' }\n"
        } else {
            ""
        };
        fs::write(
            path.join("Cargo.toml"),
            format!("[package]\nname = '{package}'\nversion = '0.1.0'\nedition = '2024'\n{deps}"),
        )
        .unwrap();
        fs::write(path.join("src/lib.rs"), "pub fn value() {}\n").unwrap();
    }
    fs::create_dir(root.join("reader/tests")).unwrap();
    fs::write(
        root.join("reader/tests/archive.rs"),
        "#[test] fn empty() {}\n",
    )
    .unwrap();
    let base = commit();
    let heads = [
        "model/src/lib.rs",
        "reader/tests/archive.rs",
        "writer/src/lib.rs",
    ]
    .map(|path| {
        git(&["checkout", "--detach", &base]);
        fs::write(root.join(path), "pub fn changed() {}\n").unwrap();
        commit()
    });
    fs::write(root.join("Cargo.toml"), "unrelated local change").unwrap();
    let suspects = |cases: &[&str]| {
        let tests = cases
            .iter()
            .map(|id| (id.to_string(), "empty".into()))
            .collect();
        attribute(root, &base, &heads, &tests).unwrap()
    };
    assert_eq!(suspects(&["reader"]), [0]);
    assert_eq!(suspects(&["reader::archive"]), [0, 1]);
    assert_eq!(suspects(&["reader", "writer"]), [0, 2]);
    assert!(suspects(&["reader", "unknown"]).is_empty());
    assert_eq!(
        fs::read_to_string(root.join("Cargo.toml")).unwrap(),
        "unrelated local change"
    );
}

#[test]
fn function_only_edits_match_the_selected_name_within_the_package() {
    let selection = Selection::Tests(Tests {
        functions: [("reader".to_owned(), ["empty".to_owned()].into())].into(),
        ..Tests::default()
    });
    let selected = |suite: &str, name: &str| {
        matches_case(
            &selection,
            Some(&BTreeSet::new()),
            &(suite.to_owned(), name.to_owned()),
        )
    };
    assert!(selected("reader", "archive::empty"));
    assert!(!selected("reader", "archive::read"));
    assert!(!selected("writer", "archive::empty"));
}
