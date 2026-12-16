use super::*;

#[test]
fn check_preserves_the_file_and_generation_converges() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("catalog");
    fs::write(&file, b"original").unwrap();
    assert!(generated(&file, b"next", true).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"original");
    generated(&file, b"next", false).unwrap();
    generated(&file, b"next", true).unwrap();
}

#[test]
fn replay_selects_only_failed_cases_across_shards() {
    let dir = tempfile::tempdir().unwrap();
    let shard = dir.path().join("junit-1");
    fs::create_dir(&shard).unwrap();
    fs::write(shard.join("suite.xml"),r#"<testsuites tests="2"><testsuite name="example"><testcase name="ok"/><testcase name="bad"><failure/></testcase></testsuite></testsuites>"#).unwrap();
    let mut terms = std::collections::BTreeSet::new();
    reports(dir.path(), &mut terms).unwrap();
    assert_eq!(
        terms.into_iter().collect::<Vec<_>>(),
        ["(binary_id(=example) & test(=bad))"]
    );
    fs::write(shard.join("suite.xml"), "<testsuites>").unwrap();
    assert!(reports(dir.path(), &mut Default::default()).is_err());
}
