use super::super::tests::git_ok;
use super::*;

/// Two packages, `reader` and its dependent `user`, with these files beside
/// them and one commit.
fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = ['crates/reader', 'crates/user']\nresolver = '3'\n",
    );
    for (name, dependency) in [("reader", ""), ("user", "reader = { path = '../reader' }")] {
        write(
            &format!("crates/{name}/Cargo.toml"),
            &format!(
                "[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2024'\n[dependencies]\n{dependency}\n"
            ),
        );
        write(&format!("crates/{name}/src/lib.rs"), "\n");
    }
    for (file, text) in files {
        write(file, text);
    }
    git_ok(root, &["init", "-b", "master"]);
    git_ok(root, &["add", "."]);
    git_ok(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "initial",
        ],
    );
    fixture
}

fn after_edit(root: &Path, file: &str) -> Selection {
    let path = root.join(file);
    let original = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{original}\nmore\n")).unwrap();
    let selected = changed(root, "HEAD").unwrap();
    std::fs::write(&path, original).unwrap();
    selected
}

fn only(change: impl FnOnce(&mut Tests)) -> Selection {
    let mut tests = Tests::default();
    change(&mut tests);
    Selection::Tests(tests)
}

fn functions(package: &str, names: &[&str]) -> Selection {
    only(|tests| {
        tests.functions.insert(
            package.into(),
            names.iter().map(|name| (*name).to_owned()).collect(),
        );
    })
}

#[test]
fn a_test_that_reads_prose_outside_its_package_is_selected_by_it() {
    let fixture = workspace(&[
        ("README.md", "orchard\n"),
        ("docs/query.md", "pears\n"),
        ("docs/deep/page.md", "plums\n"),
        ("docs-old/page.md", "nobody reads this\n"),
        ("crates/reader/src/lib.rs", "#[cfg(test)]\nmod tests;\n"),
        (
            "crates/reader/src/tests.rs",
            "#[test]\nfn reference_is_current() {\n    assert!(include_str!(\"../../../docs/query.md\").contains(\"pears\"));\n}\n\n\
             #[test]\nfn every_page_parses() {\n    let docs = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\"))\n        .join(\"../../docs\");\n    assert!(docs.is_dir());\n}\n\n\
             #[test]\nfn unrelated() {}\n",
        ),
        (
            "crates/reader/tests/readme.rs",
            "fn readme() -> &'static str {\n    include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../README.md\"))\n}\n\n\
             #[test]\nfn first() {\n    readme();\n}\n\n#[test]\nfn second() {}\n",
        ),
    ]);
    let root = fixture.path();
    assert_eq!(
        after_edit(root, "docs/query.md"),
        functions("reader", &["every_page_parses", "reference_is_current"])
    );
    assert_eq!(
        after_edit(root, "docs/deep/page.md"),
        functions("reader", &["every_page_parses"])
    );
    // A private helper's readers are the tests of its file.
    assert_eq!(
        after_edit(root, "README.md"),
        functions("reader", &["first", "second"])
    );
    assert!(after_edit(root, "docs-old/page.md").is_empty());

    // A removed file fails the test that includes it, so it is selected too.
    std::fs::remove_file(root.join("docs/query.md")).unwrap();
    assert_eq!(
        changed(root, "HEAD").unwrap(),
        functions("reader", &["every_page_parses", "reference_is_current"])
    );
}

#[test]
fn a_shared_helper_selects_the_package_and_production_code_its_dependents() {
    let fixture = workspace(&[
        ("docs/help.md", "help\n"),
        ("docs/sample.md", "sample\n"),
        (
            "crates/reader/src/lib.rs",
            "pub const HELP: &str = include_str!(\"../../../docs/help.md\");\n",
        ),
        (
            "crates/reader/tests/support/mod.rs",
            "pub const SAMPLE: &str = include_str!(\"../../../../docs/sample.md\");\n",
        ),
    ]);
    let root = fixture.path();
    assert_eq!(
        after_edit(root, "docs/help.md"),
        only(|tests| {
            tests.with_dependents.insert("reader".into());
        })
    );
    assert_eq!(
        after_edit(root, "docs/sample.md"),
        only(|tests| {
            tests.packages.insert("reader".into());
        })
    );
}

#[test]
fn a_file_of_one_package_also_selects_another_package_that_reads_it() {
    let fixture = workspace(&[
        ("crates/user/src/query.sql", "SELECT 1\n"),
        ("scripts/setup.sh", "true\n"),
        (
            "crates/reader/src/lib.rs",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn statement() {\n        include_str!(\"../../user/src/query.sql\");\n        include_str!(\"../../../scripts/setup.sh\");\n    }\n}\n",
        ),
    ]);
    let root = fixture.path();
    assert_eq!(
        after_edit(root, "crates/user/src/query.sql"),
        only(|tests| {
            tests.with_dependents.insert("user".into());
            tests
                .functions
                .insert("reader".into(), ["statement".to_owned()].into());
        })
    );
    // A program can run a script no source names, so one reader is not all.
    assert_eq!(after_edit(root, "scripts/setup.sh"), Selection::Workspace);

    // Declaring who reads a file narrows that, and still counts the sources.
    let manifest = root.join("crates/user/Cargo.toml");
    let declared = std::fs::read_to_string(&manifest).unwrap()
        + "[package.metadata.devkit.read-by-tests]\n'../../scripts' = ['scripts_run']\n";
    std::fs::write(manifest, declared).unwrap();
    git_ok(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-am",
            "declare",
        ],
    );
    assert_eq!(
        after_edit(root, "scripts/setup.sh"),
        only(|tests| {
            for (package, name) in [("reader", "statement"), ("user", "scripts_run")] {
                tests
                    .functions
                    .insert(package.into(), [name.to_owned()].into());
            }
        })
    );
}
