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
fn operation_names_must_be_present_and_unique() {
    validate_operations(br#"[{"name":"read"},{"name":"write"}]"#).unwrap();
    for input in [
        "[]",
        "[{}]",
        r#"[{"name":"read"},{"name":"read"}]"#,
        "malformed",
    ] {
        assert!(validate_operations(input.as_bytes()).is_err());
    }
}
