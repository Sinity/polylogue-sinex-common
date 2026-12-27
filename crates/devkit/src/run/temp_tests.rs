use super::*;

#[test]
fn managed_scratch_is_the_parent_and_drop_removes_only_our_child() {
    let owner = tempfile::tempdir().unwrap();
    fs::write(owner.path().join("keep"), b"owner").unwrap();
    let unrelated = tempfile::tempdir().unwrap();
    let one = RunTemp::with_roots(unrelated.path(), Some(owner.path())).unwrap();
    let two = RunTemp::with_roots(unrelated.path(), Some(owner.path())).unwrap();
    assert_eq!(one.directory.parent(), Some(owner.path()));
    assert_eq!(fs::canonicalize(one.path()).unwrap(), one.path());
    assert_ne!(one.directory, two.directory);
    fs::write(one.path().join("synthetic"), b"bytes").unwrap();
    let child = one.directory.clone();
    drop(one);
    assert!(!child.exists());
    assert!(two.directory.exists());
    assert_eq!(fs::read(owner.path().join("keep")).unwrap(), b"owner");
    assert!(unrelated.path().exists());
}

#[test]
fn standalone_drop_preserves_the_inherited_directory() {
    let inherited = tempfile::tempdir().unwrap();
    fs::write(inherited.path().join("keep"), b"caller").unwrap();
    let temp = RunTemp::with_roots(inherited.path(), None).unwrap();
    let child = temp.directory.clone();
    fs::write(temp.path().join("synthetic"), b"test").unwrap();
    drop(temp);
    assert!(!child.exists());
    assert_eq!(fs::read(inherited.path().join("keep")).unwrap(), b"caller");
}

#[test]
fn invalid_managed_scratch_does_not_escape_to_standalone_storage() {
    let inherited = tempfile::tempdir().unwrap();
    let absent = inherited.path().join("not-created");
    assert!(RunTemp::with_roots(inherited.path(), Some(&absent)).is_err());
    assert!(!absent.exists());
    assert_eq!(fs::read_dir(inherited.path()).unwrap().count(), 0);
}

#[test]
fn a_long_managed_root_is_given_to_tests_without_a_link() {
    let owner = tempfile::tempdir().unwrap();
    let long = fs::canonicalize(owner.path())
        .unwrap()
        .join("long-job-root-".repeat(12));
    fs::create_dir(&long).unwrap();
    let temp = RunTemp::with_roots(owner.path(), Some(&long)).unwrap();
    assert_eq!(temp.path().parent(), Some(long.as_path()));
    assert_eq!(fs::canonicalize(temp.path()).unwrap(), temp.path());
}

#[test]
#[ignore = "waits to be cancelled; run explicitly under a job runner that sets DEVKIT_SCRATCH"]
fn native_cancellation_fixture() {
    let owner = PathBuf::from(env::var_os("DEVKIT_SCRATCH").expect("job-owned scratch required"));
    let temp = RunTemp::new().unwrap();
    assert_eq!(temp.directory.parent(), Some(owner.as_path()));
    fs::write(temp.path().join("synthetic-wal"), vec![7; 1 << 20]).unwrap();
    fs::write(
        owner.join("fixture-ready.json"),
        serde_json::json!({
            "pid": process::id(), "directory": temp.directory,
        })
        .to_string(),
    )
    .unwrap();
    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the job was not cancelled within 30 seconds"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
