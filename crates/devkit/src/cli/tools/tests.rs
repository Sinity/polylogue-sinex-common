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

#[test]
fn doctor_compares_the_compiler_with_a_numbered_pin_only() {
    let rustc = "rustc 1.98.1 (abc 2026-01-01)";
    let pin =
        |channel: &str| doctor::pinned(&format!("[toolchain]\nchannel = \"{channel}\"\n"), rustc);
    assert!(pin("1.98.1").is_ok());
    assert!(pin("1.98").is_ok());
    assert!(pin("stable").is_ok());
    assert!(doctor::pinned("", rustc).is_ok());
    assert!(pin("1.9").unwrap_err().contains("pins 1.9"));
    assert!(pin("1.97.0").is_err());
}
