use super::*;

fn packages() -> Vec<Package> {
    vec![
        package("model", "/w/crates/model", &[]),
        package("store", "/w/crates/store", &["model"]),
        package("xtask", "/w/xtask", &[]),
    ]
}

fn package(name: &str, directory: &str, dependencies: &[&str]) -> Package {
    Package {
        name: name.into(),
        directory: PathBuf::from(directory),
        tests: vec![],
        roots: vec![PathBuf::from(directory).join("src/lib.rs")],
        dependencies: dependencies.iter().map(|d| (*d).to_owned()).collect(),
        read_by_tests: vec![],
        git_dependencies: BTreeSet::new(),
    }
}

fn changed_files(root: &Path, base: &str) -> Result<Vec<String>, String> {
    Ok(Changes::capture(root, base, &Tree::observe(root))?.files)
}

/// The selection alone, for cases about what is selected and not why.
fn select(
    root: &Path,
    files: &[String],
    packages: &[Package],
    changed_tests: impl Fn(&str, &Package) -> Option<BTreeSet<String>>,
) -> Selection {
    trace(root, files, packages, &BTreeMap::new(), changed_tests).0
}

fn narrowed(
    root: &Path,
    args: &[String],
    narrowing: &Narrowing,
) -> Result<(Vec<String>, bool), String> {
    nextest_args(root, &Tree::observe(root), args, narrowing)
        .map(|narrowed| (narrowed.args, narrowed.unchanged))
}

fn no_functions(_: &str, _: &Package) -> Option<BTreeSet<String>> {
    None
}

fn tests(
    with_dependents: &[&str],
    packages: &[&str],
    binaries: &[(&str, &str)],
    functions: &[(&str, &[&str])],
) -> Selection {
    Selection::Tests(Tests {
        with_dependents: with_dependents.iter().map(|p| (*p).to_owned()).collect(),
        packages: packages.iter().map(|p| (*p).to_owned()).collect(),
        binaries: binaries
            .iter()
            .map(|(p, b)| ((*p).to_owned(), (*b).to_owned()))
            .collect(),
        functions: functions
            .iter()
            .map(|(p, names)| {
                (
                    (*p).to_owned(),
                    names.iter().map(|n| (*n).to_owned()).collect(),
                )
            })
            .collect(),
    })
}

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn changed_files_map_to_their_packages() {
    let root = Path::new("/w");
    let selection = select(
        root,
        &files(&["crates/store/src/lib.rs", "crates/model/README.md"]),
        &packages(),
        no_functions,
    );
    assert_eq!(selection, tests(&["model", "store"], &[], &[], &[]));
    assert_eq!(
        selection.filterset().unwrap(),
        "rdeps(=model) | rdeps(=store)"
    );
}

#[test]
fn files_outside_packages_select_the_workspace_except_markdown() {
    let root = Path::new("/w");
    assert_eq!(
        select(
            root,
            &files(&["crates/store/src/lib.rs", "flake.nix"]),
            &packages(),
            no_functions
        ),
        Selection::Workspace
    );
    assert_eq!(
        select(
            root,
            &files(&["scripts/setup.sh"]),
            &packages(),
            no_functions
        ),
        Selection::Workspace
    );
    let nothing = select(
        root,
        &files(&[
            "docs/development.md",
            "README.md",
            ".github/workflows/check.yml",
        ]),
        &packages(),
        no_functions,
    );
    assert!(nothing.is_empty());
    assert_eq!(nothing.filterset().unwrap(), "none()");
}

#[test]
fn a_file_declared_read_by_tests_selects_those_tests() {
    let root = Path::new("/w");
    let mut packages = packages();
    packages[1].read_by_tests.push((
        lexical(Path::new("/w/crates/store/../../README.md")),
        ["readme_examples".to_owned()].into(),
    ));
    let selected = select(
        root,
        &files(&["README.md", "docs/testing.md"]),
        &packages,
        no_functions,
    );
    assert_eq!(
        selected,
        tests(&[], &[], &[], &[("store", &["readme_examples"])])
    );
    assert_eq!(
        selected.filterset().unwrap(),
        "(package(=store) & (test(readme_examples)))"
    );
}

#[test]
fn a_production_change_still_checks_later_inputs_read_by_another_package() {
    let mut members = packages();
    members[2].read_by_tests.push((
        PathBuf::from("/w/crates/store/src/format.rs"),
        ["format_example".to_owned()].into(),
    ));
    assert_eq!(
        select(
            Path::new("/w"),
            &files(&["crates/store/src/lib.rs", "crates/store/src/format.rs"]),
            &members,
            no_functions,
        ),
        tests(&["store"], &[], &[], &[("xtask", &["format_example"])]),
    );
}

#[test]
fn a_directory_selects_new_and_deleted_inputs_by_component() {
    let mut members = packages();
    members[1]
        .read_by_tests
        .push((PathBuf::from("/w/docs"), ["examples".to_owned()].into()));
    let selection = |file| select(Path::new("/w"), &files(&[file]), &members, no_functions);
    for file in ["docs/new.md", "docs/sub/deleted.md"] {
        assert_eq!(
            selection(file),
            tests(&[], &[], &[], &[("store", &["examples"])])
        );
    }
    assert!(selection("docs-old/other.md").is_empty());
}

#[test]
fn declared_readers_must_exist_in_the_package_that_reads_the_file() {
    let mut members = packages();
    members[1].read_by_tests.push((
        PathBuf::from("/w/docs"),
        ["examples".to_owned(), "other".to_owned()].into(),
    ));
    let workspace = Workspace {
        root: "/w".into(),
        packages: members,
    };
    let case = |binary: &str, name: &str| crate::TestOutcome {
        binary: binary.into(),
        name: name.into(),
        status: crate::TestStatus::Filtered,
        duration: std::time::Duration::ZERO,
        output: None,
    };
    let mut cases = vec![case("model", "other")];
    workspace.check_input_readers(&cases).unwrap();
    cases.push(case("store", "docs::examples"));
    let error = workspace.check_input_readers(&cases).unwrap_err();
    assert!(error.contains("other"), "{error}");
    cases.push(case("store::integration", "docs::other"));
    workspace.check_input_readers(&cases).unwrap();
}

#[test]
fn packages_to_build_follow_reverse_dependencies_only_for_production_changes() {
    let workspace = Workspace {
        root: PathBuf::from("/w"),
        packages: vec![
            package("model", "/w/crates/model", &[]),
            package("store", "/w/crates/store", &["model"]),
            package("daemon", "/w/crates/daemon", &["store"]),
            package("other", "/w/crates/other", &[]),
        ],
    };
    let built = |selection: Selection| {
        workspace
            .build_scope(&selection)
            .0
            .map(|set| set.into_iter().collect::<Vec<_>>())
    };
    assert_eq!(
        built(tests(&["model"], &[], &[], &[])),
        Some(vec!["daemon".into(), "model".into(), "store".into()])
    );
    assert_eq!(
        built(tests(
            &[],
            &["store"],
            &[("other", "reads")],
            &[("model", &["a"])]
        )),
        Some(vec!["model".into(), "other".into(), "store".into()])
    );
    assert_eq!(built(tests(&[], &[], &[], &[])), Some(vec![]));
    assert_eq!(built(Selection::Workspace), None);
}

#[test]
fn integration_test_changes_narrow_to_the_declared_binary() {
    let mut packages = packages();
    packages[1].tests.push((
        "reads".into(),
        PathBuf::from("/w/crates/store/tests/reads.rs"),
    ));
    let selected = select(
        Path::new("/w"),
        &files(&["crates/store/tests/reads.rs"]),
        &packages,
        no_functions,
    );
    assert_eq!(
        selected.filterset().unwrap(),
        "(package(=store) & binary(=reads))"
    );
    assert_eq!(
        select(
            Path::new("/w"),
            &files(&["crates/store/tests/reads.rs", "crates/model/src/lib.rs"]),
            &packages,
            no_functions
        )
        .filterset()
        .unwrap(),
        "rdeps(=model) | (package(=store) & binary(=reads))"
    );
    assert_eq!(
        select(
            Path::new("/w"),
            &files(&["crates/store/tests/reads.rs", "crates/store/src/lib.rs"]),
            &packages,
            no_functions
        ),
        tests(&["store"], &[], &[], &[])
    );
}

#[test]
fn explicit_filters_intersect_changes_and_test_arguments_stay_literal() {
    for args in [
        files(&["-E", "test(reads)"]),
        files(&["--filterset=test(reads)"]),
        files(&["--filter-expr", "test(reads)"]),
        files(&["--filter-expr=test(reads)"]),
        files(&["-Etest(reads)"]),
        files(&["-E=test(reads)"]),
    ] {
        assert!(
            intersect_filter(&args, "rdeps(=store)")
                .unwrap()
                .last()
                .unwrap()
                .contains("(test(reads)) & (rdeps(=store))")
        );
    }
    assert_eq!(
        intersect_filter(&files(&["--", "--changed"]), "none()").unwrap(),
        files(&["-E", "none()", "--", "--changed"])
    );
    assert!(intersect_filter(&files(&["-E"]), "none()").is_err());
}

pub(super) fn git_ok(root: &Path, args: &[&str]) {
    git(root, args).unwrap();
}

#[test]
fn diff_includes_commits_index_working_files_untracked_and_both_sides_of_renames() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["base", "other"] {
        std::fs::create_dir_all(root.join(name).join("src")).unwrap();
        std::fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2024'\n"),
        )
        .unwrap();
        std::fs::write(root.join(name).join("src/lib.rs"), "pub fn value() {}\n").unwrap();
    }
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = ['base', 'other']\nresolver = '3'\n",
    )
    .unwrap();
    git_ok(root, &["init", "-b", "master"]);
    git_ok(root, &["add", "Cargo.toml", "base", "other"]);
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
    git_ok(root, &["branch", "baseline"]);
    assert!(changed(root, "baseline").unwrap().is_empty());
    assert_eq!(changed_files(root, "baseline").unwrap(), [""; 0]);
    std::fs::write(root.join("base/src/lib.rs"), "pub fn changed() {}\n").unwrap();
    git_ok(root, &["add", "base/src/lib.rs"]);
    git_ok(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "changed",
        ],
    );
    assert_eq!(
        changed(root, "baseline").unwrap(),
        tests(&["base"], &[], &[], &[])
    );
    assert_eq!(
        changed_files(root, "baseline").unwrap(),
        ["base/src/lib.rs"]
    );
    let source = Tree::observe(root);
    let captured = Changes::capture(root, "baseline", &source).unwrap();
    assert_eq!(captured.base(), captured.merge_base());
    assert_ne!(Some(captured.base()), source.head.as_deref());
    git_ok(root, &["branch", "-f", "baseline", "HEAD"]);
    let workspace = Workspace::read(root).unwrap();
    assert!(changed(root, "baseline").unwrap().is_empty());
    assert_eq!(captured.files(), ["base/src/lib.rs"]);
    assert_eq!(
        workspace.plan(&captured).unwrap().selection,
        tests(&["base"], &[], &[], &[])
    );

    git_ok(root, &["branch", "current"]);
    std::fs::write(root.join("base/src/main.rs"), "fn main() {}\n").unwrap();
    assert!(
        workspace
            .plan(&captured)
            .unwrap_err()
            .contains("checkout changed")
    );
    std::fs::rename(
        root.join("base/src/lib.rs"),
        root.join("other/src/moved.rs"),
    )
    .unwrap();
    git_ok(
        root,
        &[
            "add",
            "base/src/lib.rs",
            "base/src/main.rs",
            "other/src/moved.rs",
        ],
    );
    assert_eq!(
        changed(root, "current").unwrap(),
        tests(&["base", "other"], &[], &[], &[])
    );
    std::fs::write(root.join("new config\nfile.nix"), "{}\n").unwrap();
    assert_eq!(changed(root, "current").unwrap(), Selection::Workspace);
    // The listing a product follows is the one the selection was made from:
    // the removed and the added side of the rename, then the untracked file.
    assert_eq!(
        changed_files(root, "current").unwrap(),
        [
            "base/src/lib.rs",
            "base/src/main.rs",
            "other/src/moved.rs",
            "new config\nfile.nix"
        ]
    );
    assert!(changed(root, "missing-ref").is_err());
    assert!(changed_files(root, "missing-ref").is_err());
}

#[test]
fn git_diff_narrows_test_bodies_but_keeps_helpers_at_package_scope() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'test-selection'\nversion = '0.1.0'\nedition = '2024'\n[workspace]\n",
    )
    .unwrap();
    let source = "fn helper() -> u8 { 1 }\n#[test]\nfn reads() {\n    assert_eq!(helper(), 1);\n}\n#[test]\nfn writes() {}\n";
    std::fs::write(root.join("src/lib.rs"), source).unwrap();
    git_ok(root, &["init", "-b", "master"]);
    git_ok(root, &["add", "Cargo.toml", "src/lib.rs"]);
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
    std::fs::write(
        root.join("src/lib.rs"),
        source.replace("helper(), 1", "helper(), 2"),
    )
    .unwrap();
    // A span's offset counts all source text the thread still holds.
    let next_span = || format!("{:?}", syn::parse_str::<syn::Ident>("x").unwrap().span());
    let before = next_span();
    assert_eq!(
        changed(root, "HEAD").unwrap().filterset().unwrap(),
        "(package(=test-selection) & (test(reads)))"
    );
    assert_eq!(next_span(), before, "a selection retains the files it read");
    let mut relative = PathBuf::new();
    for _ in std::env::current_dir().unwrap().ancestors().skip(1) {
        relative.push("..");
    }
    relative.push(root.strip_prefix("/").unwrap());
    assert_eq!(
        changed(&relative, "HEAD").unwrap(),
        changed(root, "HEAD").unwrap()
    );
    let none = Narrowing::default();
    let (args, unchanged) =
        narrowed(root, &files(&["--base=HEAD", "-E", "test(reads)"]), &none).unwrap();
    assert!(!unchanged);
    assert_eq!(
        args,
        files(&[
            "-E",
            "(test(reads)) & ((package(=test-selection) & (test(reads))))",
            "-p",
            "test-selection"
        ])
    );
    assert_eq!(
        narrowed(
            root,
            &files(&["--base", "HEAD", "-E", "test(reads)"]),
            &none
        )
        .unwrap(),
        (args.clone(), false)
    );
    // A merge check's base selects as `--base` does.
    let merge = Narrowing {
        base: Some("HEAD".into()),
        rerun: None,
        failed: None,
    };
    assert_eq!(
        narrowed(root, &files(&["-E", "test(reads)"]), &merge).unwrap(),
        (args, false)
    );
    assert!(narrowed(root, &files(&["--base"]), &none).is_err());
    // A caller's own package choice is kept, and arguments after `--` stay last.
    assert_eq!(
        narrowed(
            root,
            &files(&["--base=HEAD", "--workspace", "--", "--nocapture"]),
            &none,
        )
        .unwrap()
        .0,
        files(&[
            "--workspace",
            "-E",
            "(package(=test-selection) & (test(reads)))",
            "--",
            "--nocapture"
        ])
    );
    std::fs::write(
        root.join("src/lib.rs"),
        source.replace("u8 { 1 }", "u8 { 2 }"),
    )
    .unwrap();
    assert_eq!(
        changed(root, "HEAD").unwrap(),
        tests(&["test-selection"], &[], &[], &[])
    );
}

#[test]
fn calls_to_a_changed_test_keep_the_package_and_its_dependents() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'test-calls'\nversion = '0.1.0'\nedition = '2024'\n[workspace]\n",
    )
    .unwrap();
    let source =
        "#[test]\nfn reads() {\n    assert_eq!(1, 1);\n}\n#[test]\nfn writes() { reads(); }\n";
    std::fs::write(root.join("src/lib.rs"), source).unwrap();
    git_ok(root, &["init", "-b", "master"]);
    git_ok(root, &["add", "Cargo.toml", "src/lib.rs"]);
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
    std::fs::write(root.join("src/lib.rs"), source.replace("1, 1", "2, 2")).unwrap();
    assert_eq!(
        changed(root, "HEAD").unwrap(),
        tests(&["test-calls"], &[], &[], &[])
    );
}

#[test]
fn workspace_settings_select_everything_even_when_a_package_lives_at_the_root() {
    let packages = vec![package("root", "/w", &[])];
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "flake.nix",
        "flake.lock",
        ".config/nextest.toml",
        ".cargo/config.toml",
    ] {
        assert_eq!(
            select(Path::new("/w"), &files(&[file]), &packages, no_functions),
            Selection::Workspace,
            "{file}"
        );
    }
}

#[test]
fn test_only_modules_select_their_package_without_dependents() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    for (name, dependencies) in [("core", ""), ("user", "core = { path = '../core' }")] {
        std::fs::create_dir_all(root.join(name).join("src")).unwrap();
        std::fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2024'\n[dependencies]\n{dependencies}\n"),
        )
        .unwrap();
        std::fs::write(root.join(name).join("src/lib.rs"), "\n").unwrap();
    }
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = ['core', 'user']\nresolver = '3'\n",
    )
    .unwrap();
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "core/src/lib.rs",
        "pub mod parse;\nmod moved;\n#[cfg(all(test, unix))]\nmod tests;\n",
    );
    write("core/src/tests.rs", "fn helper() {}\n");
    write(
        "core/src/parse.rs",
        "pub fn parse() {}\n#[cfg(test)]\nmod tests;\n",
    );
    write("core/src/parse/tests.rs", "mod cases;\n");
    write("core/src/parse/tests/cases.rs", "fn case() {}\n");
    write(
        "core/src/moved.rs",
        "#[cfg(test)]\n#[path = \"elsewhere.rs\"]\nmod tests;\n",
    );
    write("core/src/moved/tests.rs", "fn unused() {}\n");
    write("core/src/elsewhere.rs", "fn shared() {}\n");
    write("core/tests/support/helpers.rs", "pub fn helper() {}\n");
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
    let after_change = |file: &str| {
        let path = root.join(file);
        let original = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{original}fn added() {{}}\n")).unwrap();
        let selected = changed(root, "HEAD").unwrap();
        std::fs::write(&path, original).unwrap();
        selected
    };
    for file in [
        "core/src/tests.rs",
        "core/src/parse/tests.rs",
        "core/src/parse/tests/cases.rs",
        // A shared helper of the package's integration tests.
        "core/tests/support/helpers.rs",
    ] {
        assert_eq!(
            after_change(file),
            tests(&[], &["core"], &[], &[]),
            "{file}"
        );
    }
    // Production code, and a file reached through `#[path]`, reach dependents.
    for file in ["core/src/parse.rs", "core/src/elsewhere.rs"] {
        assert_eq!(
            after_change(file),
            tests(&["core"], &[], &[], &[]),
            "{file}"
        );
    }
    let workspace = Workspace::read(root).unwrap();
    assert_eq!(
        workspace.build_scope(&after_change("core/src/tests.rs")).0,
        Some(["core".to_owned()].into())
    );
    assert_eq!(
        workspace.build_scope(&after_change("core/src/parse.rs")).0,
        Some(["core".to_owned(), "user".to_owned()].into())
    );
}

#[test]
fn a_rerun_runs_only_the_failed_tests_and_builds_their_packages() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("junit.xml");
    std::fs::write(
        &report,
        r#"<testsuites tests="4">
        <testsuite name="polylogue-store">
            <testcase name="writer::a"><failure/></testcase>
            <testcase name="writer::b"/>
        </testsuite>
        <testsuite name="polylogue::e2e">
            <testcase name="cli::c"><failure/><rerunFailure/></testcase>
            <testcase name="cli::d"><flakyFailure/></testcase>
        </testsuite></testsuites>"#,
    )
    .unwrap();
    let rerun = Narrowing {
        base: None,
        rerun: Some(dir.path().to_owned()),
        failed: None,
    };
    let failed = "(binary_id(=polylogue-store) & test(=writer::a)) \
                  | (binary_id(=polylogue::e2e) & test(=cli::c))";
    assert_eq!(
        narrowed(
            dir.path(),
            &files(&["--workspace", "-E", "kind(test)"]),
            &rerun
        )
        .unwrap(),
        (
            files(&["--workspace", "-E", &format!("(kind(test)) & ({failed})")]),
            false
        )
    );
    assert_eq!(
        narrowed(dir.path(), &[], &rerun).unwrap(),
        (
            files(&["-E", failed, "-p", "polylogue", "-p", "polylogue-store"]),
            false
        )
    );
    std::fs::write(
        &report,
        r#"<testsuites tests="1"><testsuite name="client">
        <testcase name="restart"><failure/></testcase></testsuite></testsuites>"#,
    )
    .unwrap();
    let filter = "(binary_id(=client) & test(=restart))";
    assert_eq!(
        narrowed(dir.path(), &files(&["--locked", "--tests"]), &rerun).unwrap(),
        (
            files(&["--locked", "--lib", "-E", filter, "-p", "client"]),
            false
        )
    );
    assert_eq!(
        narrowed(dir.path(), &files(&["--tests", "--workspace"]), &rerun).unwrap(),
        (files(&["--tests", "--workspace", "-E", filter]), false)
    );
    std::fs::write(
        &report,
        r#"<testsuites tests="1"><testsuite name="polylogue-store">
        <testcase name="writer::a"/></testsuite></testsuites>"#,
    )
    .unwrap();
    assert_eq!(narrowed(dir.path(), &[], &rerun).unwrap(), (vec![], true));
    let explicit = Narrowing {
        failed: Some([("client".into(), "restart".into())].into()),
        ..rerun
    };
    assert!(narrowed(dir.path(), &[], &explicit).is_err());
}

#[test]
fn every_changed_file_names_the_rule_it_selected_by() {
    let members = packages();
    let readers = BTreeMap::from([(
        PathBuf::from("/w/README.md"),
        vec![Rule::ReadByTests(
            "store".into(),
            ["readme_examples_run".to_owned()].into(),
        )],
    )]);
    let owner = members[0].clone();
    let source = |name: &str| {
        let directory = owner.directory.strip_prefix("/w").unwrap();
        directory.join(name).display().to_string()
    };
    let changed = [
        source("src/lib.rs"),
        source("src/other.rs"),
        "README.md".to_owned(),
        "docs/guide.md".to_owned(),
    ];
    let (selection, rules) = trace(Path::new("/w"), &changed, &members, &readers, no_functions);
    let names: Vec<(&str, Vec<&str>)> = rules
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.rules.iter().map(Rule::name).collect(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            (changed[0].as_str(), vec!["package"]),
            (changed[1].as_str(), vec!["covered"]),
            ("README.md", vec!["read-by-tests"]),
            ("docs/guide.md", vec!["no-tests"]),
        ]
    );
    // The rules alone reproduce the selection a run uses.
    let mut replayed = Tests::default();
    for rule in rules.iter().flat_map(|file| &file.rules) {
        rule.apply(&mut replayed);
    }
    replayed.normalize();
    assert_eq!(Selection::Tests(replayed), selection);

    let (selection, rules) = trace(
        Path::new("/w"),
        &files(&["docs/guide.md", "Cargo.lock"]),
        &members,
        &readers,
        no_functions,
    );
    assert_eq!(selection, Selection::Workspace);
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].path, "Cargo.lock");
    assert_eq!(rules[0].rules, [Rule::WorkspaceSetting]);
}

#[test]
fn a_failed_run_is_taken_out_of_the_arguments_once() {
    let taken = |args: &[&str]| take_failed(&files(args));
    assert_eq!(
        taken(&["-p", "one", "--failed", "12", "--", "--failed", "x"]).unwrap(),
        (files(&["-p", "one", "--", "--failed", "x"]), Some(12))
    );
    assert_eq!(taken(&["--failed=7"]).unwrap(), (vec![], Some(7)));
    assert_eq!(
        taken(&["--failed-later"]).unwrap(),
        (files(&["--failed-later"]), None)
    );
    for refused in [
        &["--failed"][..],
        &["--failed", "last"],
        &["--failed=1", "--failed=2"],
    ] {
        assert!(taken(refused).is_err(), "{refused:?}");
    }
    let only = Narrowing {
        failed: Some([("store".to_owned(), "writes".to_owned())].into()),
        ..Narrowing::default()
    };
    assert_eq!(
        narrowed(
            Path::new("/w"),
            &files(&["--all-features", "-E", "test(w)"]),
            &only
        )
        .unwrap(),
        (
            files(&[
                "--all-features",
                "-E",
                "(test(w)) & ((binary_id(=store) & test(=writes)))",
                "-p",
                "store"
            ]),
            false
        )
    );
}

#[test]
fn a_moving_base_cannot_widen_the_recorded_plan_after_package_selection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |path: &str, body: &str| std::fs::write(root.join(path), body).unwrap();
    let commit = || {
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
                "change",
            ],
        );
    };
    git_ok(root, &["init", "-b", "master"]);
    write(
        "Cargo.toml",
        "[workspace]\nmembers=['a','b']\nresolver='3'\n",
    );
    for name in ["a", "b"] {
        std::fs::create_dir_all(root.join(name).join("src")).unwrap();
        write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n"),
        );
        write(&format!("{name}/src/lib.rs"), "");
    }
    commit();
    write("a/src/lib.rs", "pub fn a() {}");
    commit();
    git_ok(root, &["branch", "comparison"]);
    write("b/src/lib.rs", "pub fn b() {}");
    commit();
    let mut run = crate::Run::unrecorded("fixture", "test", &[]);
    run.root = root.into();
    run.tree = Tree::observe(root);
    let base = git(root, &["rev-parse", "comparison"]).unwrap();
    let selected = run
        .select_tests(
            "test",
            crate::Nextest {
                args: files(&["--base", "comparison"]),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        selected.comparison().unwrap().plan.build,
        Some(["b".to_string()].into())
    );
    git_ok(root, &["branch", "-f", "comparison", "HEAD~2"]);
    // Stop at setup. The execution record must still describe the build of b.
    let result = run.run_selected(&selected, |_| Err("stop before cargo".into()));
    assert_eq!(result.unwrap_err().to_string(), "stop before cargo");
    let recorded = &run.selections[0];
    assert_eq!(recorded["changes"]["base"], base.trim());
    assert_eq!(recorded["changes"]["packages"], serde_json::json!(["b"]));
    assert_eq!(
        recorded["arguments"],
        serde_json::json!(["-E", "rdeps(=b)", "-p", "b"])
    );
}

#[test]
fn explicit_failed_tests_cannot_pass_on_an_unchanged_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_ok(root, &["init", "-b", "master"]);
    std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers=[]\n").unwrap();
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
    let narrowing = Narrowing {
        failed: Some([("app".into(), "failed_test".into())].into()),
        ..Narrowing::default()
    };
    assert!(narrowed(root, &files(&["--base", "HEAD"]), &narrowing).is_err());
}

#[test]
fn isolated_failures_keep_the_workspace_builds_unified_features() {
    use crate::{Nextest, Run, TestStatus};
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    for (name, deps, source) in [
        (
            "shared",
            "[features]\nstrict=[]",
            "pub const STRICT: bool = cfg!(feature=\"strict\");",
        ),
        (
            "producer",
            "[dev-dependencies]\nshared={path='../shared',features=['strict']}",
            "",
        ),
        (
            "consumer",
            "[dependencies]\nshared={path='../shared'}",
            "#[test] fn sensitive() { assert!(!shared::STRICT); }",
        ),
    ] {
        let member = root.join(name);
        fs::create_dir_all(member.join("src")).unwrap();
        fs::write(
            member.join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n{deps}\n"),
        )
        .unwrap();
        fs::write(member.join("src/lib.rs"), source).unwrap();
    }
    let manifest = "[workspace]\nmembers=['shared','producer','consumer']\nresolver='3'\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    fs::write(root.join(".gitignore"), "/Cargo.lock\n/target/\n").unwrap();
    git_ok(&root, &["init", "-q"]);
    git_ok(&root, &["add", "."]);
    git_ok(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    );
    // Only the candidate contains this package. The base must still build
    // producer, even though no test in producer failed.
    fs::create_dir_all(root.join("added/src")).unwrap();
    fs::write(
        root.join("added/Cargo.toml"),
        "[package]\nname='added'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    fs::write(root.join("added/src/lib.rs"), "").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        manifest.replace("'consumer'", "'consumer','added'"),
    )
    .unwrap();

    let execute = |args, junit| {
        let mut run = Run::unrecorded("fixture", "check", &[]);
        run.root = root.clone();
        run.tree = Tree::observe(&root);
        run.nextest(
            "test",
            &Nextest {
                args,
                env: vec![(
                    "CARGO_TARGET_DIR".into(),
                    root.join("target").display().to_string(),
                )],
                junit,
                ..Default::default()
            },
        )
        .unwrap();
        run.tests
            .iter()
            .find(|t| t.name == "sensitive")
            .unwrap()
            .status
    };
    let report = dir.path().join("failed.xml");
    let args = files(&["--offline", "--tests"]);
    assert_eq!(
        execute(files(&["--offline", "-p", "consumer"]), None),
        TestStatus::Passed
    );
    assert_eq!(
        execute(
            files(&["--offline", "--tests", "--base=HEAD"]),
            Some(report.clone())
        ),
        TestStatus::Failed
    );
    let retry = Narrowing {
        base: Some("HEAD".into()),
        rerun: Some(report.clone()),
        failed: None,
    };
    let (alone, empty) = narrowed(&root, &args, &retry).unwrap();
    assert!(!empty);
    assert_eq!(execute(alone, None), TestStatus::Failed);

    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let at_base = Narrowing {
        base: None,
        rerun: Some(report),
        failed: None,
    };
    let (base, empty) = narrowed(&root, &args, &at_base).unwrap();
    assert!(!empty);
    // Without producer's feature the first case would wrongly block an
    // existing failure, and the second would forgive a regression.
    let old_failure = execute(base.clone(), None);
    fs::write(
        root.join("consumer/src/lib.rs"),
        "#[test] fn sensitive() { assert!(shared::STRICT); }",
    )
    .unwrap();
    let regression = execute(base, None);
    assert_eq!(
        (old_failure, regression),
        (TestStatus::Failed, TestStatus::Passed)
    );
}
