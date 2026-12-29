use super::*;
use std::collections::BTreeSet;

#[test]
fn statuses_and_failure_output() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="4" failures="1" errors="0">
  <testsuite name="polylogue-store" tests="4">
    <testcase name="passes" classname="polylogue-store" time="0.010"/>
    <testcase name="fails" classname="polylogue-store" time="1.500">
      <failure message="thread panicked" type="test failure">assertion failed</failure>
      <system-out>out line</system-out>
      <system-err>err line</system-err>
    </testcase>
    <testcase name="retried" classname="polylogue-store" time="0.2">
      <flakyFailure message="first try" type="test failure">boom</flakyFailure>
    </testcase>
    <testcase name="ignored" classname="polylogue-store" time="0"><skipped/></testcase>
  </testsuite>
</testsuites>"#;
    let tests = outcomes(xml).unwrap();
    let status: Vec<_> = tests.iter().map(|t| (t.name.as_str(), t.status)).collect();
    assert_eq!(
        status,
        [
            ("passes", TestStatus::Passed),
            ("fails", TestStatus::Failed),
            ("retried", TestStatus::Flaky),
            ("ignored", TestStatus::Skipped)
        ]
    );
    let failed = &tests[1];
    assert_eq!(failed.binary, "polylogue-store");
    assert_eq!(failed.duration, Duration::from_millis(1500));
    let output = failed.output.as_deref().unwrap();
    assert!(
        output.contains("thread panicked")
            && output.contains("out line")
            && output.contains("err line")
    );
    assert!(!output.contains("assertion failed"));
    assert!(tests[0].output.is_none());
}

#[test]
fn unknown_skip_reasons_stay_skipped_and_keep_the_reason() {
    let tests = outcomes(r#"<testsuites tests="1"><testsuite name="probe"><testcase name="unknown"><skipped message="a future reason"/></testcase></testsuite></testsuites>"#).unwrap();
    assert_eq!(tests[0].status, TestStatus::Skipped);
    assert!(
        tests[0]
            .output
            .as_deref()
            .unwrap()
            .contains("a future reason")
    );
}

#[test]
fn absent_truncated_and_inconsistent_reports_are_not_empty_successes() {
    for xml in [
        "",
        "<testsuites tests=\"0\">",
        "<testsuites tests=\"1\"></testsuites>",
        r#"<testsuites><testsuite name="probe"><testcase name="passes"/></testsuite></testsuites>"#,
        r#"<testsuites tests="2"><testsuite name="probe"><testcase name="passes"/></testsuite></testsuites>"#,
        "<testsuites tests=\"1\"><testsuite><testcase name=\"unfinished\">",
    ] {
        assert!(outcomes(xml).is_err(), "{xml}");
    }
    assert!(outcomes("<testsuites tests=\"0\"/>").unwrap().is_empty());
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
    let tests = failed(dir.path()).unwrap().tests;
    assert_eq!(
        tests,
        BTreeSet::from([
            ("reader::archive".into(), "roundtrip".into()),
            ("reader::archive".into(), "io".into()),
        ])
    );
    assert_eq!(failed(&shard.join("junit.xml")).unwrap().tests, tests);
    fs::write(dir.path().join("broken.xml"), "<testsuites>").unwrap();
    assert!(failed(dir.path()).is_err());
}

#[test]
fn failure_output_keeps_escaped_characters() {
    let tests = outcomes(
        r#"<testsuites tests="1"><testsuite name="s"><testcase name="t"><failure/>
        <system-err>left: &lt;6&gt; &amp; &#39;x&#39;</system-err></testcase></testsuite></testsuites>"#,
    )
    .unwrap();
    assert!(
        tests[0]
            .output
            .as_deref()
            .unwrap()
            .contains("left: <6> & 'x'"),
        "{:?}",
        tests[0].output
    );
}

#[test]
fn one_retry_cannot_combine_different_feature_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let report = |name: &str, packages: &[&str]| {
        let mut xml = format!(
            "<testsuites tests='1'><testsuite name='consumer'><testcase name='{name}'><failure/></testcase></testsuite></testsuites>"
        );
        record_packages(&mut xml, packages.iter().copied());
        fs::write(dir.path().join(format!("{name}.xml")), xml).unwrap();
    };
    report("a", &["consumer", "producer"]);
    report("b", &["producer", "consumer"]);
    let both = failed(dir.path()).unwrap();
    assert_eq!(both.tests.len(), 2);
    assert!(both.packages.contains("producer"));
    report("c", &["consumer"]);
    assert!(failed(dir.path()).is_err());
}
