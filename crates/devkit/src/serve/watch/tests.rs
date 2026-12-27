use super::*;

#[test]
fn observes_edits_during_initial_build_and_directory_changes() {
    let directory = tempfile::tempdir().unwrap();
    // The watch reports resolved paths.
    let checkout = fs::canonicalize(directory.path()).unwrap();
    let source = checkout.join("crates/demo/src");
    let embedded = source.join("query.sql");
    let scratch = checkout.join("scratch");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir(&scratch).unwrap();
    fs::write(&embedded, b"SELECT 1").unwrap();

    let mut watch = SourceWatch::new(&checkout, &["Cargo.toml", "crates"], &scratch).unwrap();
    let before_build = watch.fingerprint().unwrap();
    // An editor can replace a file while the initial build is running.
    let replacement = source.join(".replace");
    fs::write(&replacement, b"SELECT 2").unwrap();
    fs::rename(replacement, &embedded).unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    let after_edit = watch.fingerprint().unwrap();
    assert_ne!(after_edit, before_build);

    let child = source.join("generated-module");
    fs::create_dir(&child).unwrap();
    let module = child.join("mod.rs");
    fs::write(&module, b"const VALUE: u8 = 1;").unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    let after_create = watch.fingerprint().unwrap();
    assert_ne!(after_create, after_edit);
    assert!(watch.watched.contains_key(&child));

    let renamed = source.join("renamed-module");
    fs::rename(&child, &renamed).unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    let after_rename = watch.fingerprint().unwrap();
    assert_ne!(after_rename, after_create);
    assert!(!watch.watched.contains_key(&child));
    assert!(watch.watched.contains_key(&renamed));

    fs::remove_dir_all(renamed).unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    assert_eq!(watch.fingerprint().unwrap(), after_edit);
}

#[test]
fn fingerprints_source_bytes_and_ignores_sandbox_and_outputs() {
    let directory = tempfile::tempdir().unwrap();
    // The watch reports resolved paths.
    let checkout = fs::canonicalize(directory.path()).unwrap();
    let source = checkout.join("crates/demo");
    let scratch = source.join("sandbox");
    let build = source.join("target");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&build).unwrap();
    let manifest = source.join("Cargo.toml");
    fs::write(&manifest, b"name = 'probe'").unwrap();
    let mut watch = SourceWatch::new(&checkout, &["Cargo.toml", "crates"], &scratch).unwrap();
    let before = watch.fingerprint().unwrap();

    fs::write(scratch.join("input.json"), b"synthetic input").unwrap();
    fs::write(build.join("generated.rs"), b"synthetic output").unwrap();
    fs::write(&manifest, b"name = 'probe'").unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    assert_eq!(watch.fingerprint().unwrap(), before);
    assert!(!watch.watched.contains_key(&scratch));
    assert!(!watch.watched.contains_key(&build));
}

#[test]
fn watches_one_file_outside_the_checkout_without_its_neighbours() {
    let checkout = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let bindings = elsewhere.path().join("bindings.json");
    let neighbour = elsewhere.path().join("neighbour.json");
    fs::write(&bindings, b"{}").unwrap();
    let inputs = [Path::new("crates"), &bindings];
    let mut watch = SourceWatch::new(checkout.path(), &inputs, scratch.path()).unwrap();
    let before = watch.fingerprint().unwrap();

    fs::write(&neighbour, b"[]").unwrap();
    assert!(!watch.changed(Duration::from_millis(200)).unwrap());

    // Saved the way an editor does.
    fs::write(&neighbour, b"[1]").unwrap();
    fs::rename(&neighbour, &bindings).unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    let after = watch.fingerprint().unwrap();
    assert_ne!(after, before);

    fs::remove_file(&bindings).unwrap();
    assert!(watch.changed(Duration::from_secs(5)).unwrap());
    assert_ne!(watch.fingerprint().unwrap(), after);
}
