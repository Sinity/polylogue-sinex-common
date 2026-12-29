use super::*;

#[test]
fn nextest_setup_failure_marks_the_run_failed_before_building() {
    let fixture = tempfile::tempdir().unwrap();
    let target = fixture.path().join("not-a-directory");
    fs::write(&target, "").unwrap();
    let mut run = Run::unrecorded("devkit-setup-probe", "test", &[]);
    run.root = fixture.path().into();
    run.target = Some(target.clone());
    let result = run.nextest_with(
        "test",
        &Nextest {
            tmpfs: true,
            ..Nextest::default()
        },
        || panic!("building must wait for successful setup"),
        &["nextest", "run"],
        |_| Ok(Vec::new()),
    );
    assert!(result.is_err());
    let failure = run
        .failure
        .as_deref()
        .expect("setup failure must be recorded");
    assert!(failure.starts_with("test setup: "), "{failure}");
    assert!(failure.contains(&target.display().to_string()), "{failure}");
    assert_eq!(run.finish(), ExitCode::FAILURE);
}

#[test]
fn overridden_target_records_this_runs_outcomes_and_leaves_stale_xml_alone() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"devkit-report-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n").unwrap();
    fs::write(root.join("src/lib.rs"), "#[test] fn fresh_pass() {}\n#[test] fn fresh_failure() { panic!(\"expected failure\"); }\n#[test] #[ignore] fn ignored_case() {}\n").unwrap();
    let stale_path = root.join("target/nextest/default/devkit-junit.xml");
    fs::create_dir_all(stale_path.parent().unwrap()).unwrap();
    let stale = "<testsuites><testsuite name=\"stale\"><testcase name=\"stale_test\" classname=\"stale\" time=\"0\"/></testsuite></testsuites>";
    fs::write(&stale_path, stale).unwrap();
    // A quote and space also distinguish correctly escaped TOML paths.
    let target = root.join("other target \"quoted\"");
    let mut run = Run::unrecorded("devkit-report-probe", "test", &[]);
    run.root = root.into();
    run.target = Some(target.clone());
    let result = run.nextest(
        "test",
        &Nextest {
            args: vec!["--offline".into()],
            env: vec![("CARGO_TARGET_DIR".into(), target.display().to_string())],
            ..Nextest::default()
        },
    );
    assert!(
        result.is_err(),
        "the planted fixture failure must be returned"
    );
    let outcomes: std::collections::BTreeMap<_, _> = run
        .tests
        .iter()
        .map(|test| (test.name.as_str(), &test.status))
        .collect();
    assert_eq!(outcomes.len(), 3, "{:?}", run.tests);
    assert_eq!(outcomes.get("fresh_pass"), Some(&&TestStatus::Passed));
    assert_eq!(outcomes.get("fresh_failure"), Some(&&TestStatus::Failed));
    assert_eq!(outcomes.get("ignored_case"), Some(&&TestStatus::Ignored));
    assert_eq!(fs::read_to_string(stale_path).unwrap(), stale);
    assert!(!target.join("nextest/default/devkit-junit.xml").exists());
    assert!(!target.join("devkit-nextest.toml").exists());
}

#[test]
fn selected_report_keeps_skip_reasons() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"devkit-selection-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n").unwrap();
    fs::write(root.join("src/lib.rs"), "#[test] fn selected() {}\n#[test] fn excluded() {}\n#[test] #[ignore] fn ignored_case() {}\n").unwrap();
    let mut run = Run::unrecorded("devkit-selection-probe", "test", &[]);
    run.root = root.into();
    // Nested fixture builds must not inherit the enclosing job's selected cache.
    let target = root.join("selected target \"quoted\"");
    run.target = Some(target.clone());
    let target_env = vec![("CARGO_TARGET_DIR".into(), target.display().to_string())];
    run.nextest(
        "test",
        &Nextest {
            args: vec!["--offline".into(), "-E".into(), "test(selected)".into()],
            env: target_env.clone(),
            ..Nextest::default()
        },
    )
    .unwrap();
    assert!(
        target.join("debug").is_dir(),
        "the fixture compiles in its own selected cache"
    );
    // Nextest may create workspace-relative store metadata, but Cargo's build
    // artifacts must stay under this fixture's selected target.
    assert!(!root.join("target/debug").exists());
    assert_eq!(
        run.tests
            .iter()
            .filter(|test| matches!(
                test.status,
                TestStatus::Ignored | TestStatus::Filtered | TestStatus::Skipped
            ))
            .count(),
        2
    );
    assert_eq!(run.tests.len(), 3, "{:?}", run.tests);
    let status = |run: &Run, name: &str| {
        run.tests
            .iter()
            .find(|test| test.name == name)
            .unwrap()
            .status
    };
    assert_eq!(status(&run, "selected"), TestStatus::Passed);
    assert_eq!(status(&run, "excluded"), TestStatus::Filtered);
    assert_eq!(status(&run, "ignored_case"), TestStatus::Ignored);
    assert!(
        run.tests
            .iter()
            .filter(|test| test.status != TestStatus::Passed)
            .all(|test| test.output.is_some())
    );
    let summary = run.summary(Duration::ZERO, None, &BaseFailures::new());
    assert!(
        summary
            .contains("1 passed, 0 failed, 0 flaky, 2 skipped (1 by ignore selection, 1 filtered)"),
        "{summary}"
    );
    run.tests.clear();
    run.nextest(
        "ignored only",
        &Nextest {
            args: vec!["--offline".into(), "--run-ignored".into(), "only".into()],
            env: target_env.clone(),
            ..Nextest::default()
        },
    )
    .unwrap();
    assert_eq!(status(&run, "ignored_case"), TestStatus::Passed);
    assert_eq!(status(&run, "selected"), TestStatus::Ignored);
    assert_eq!(status(&run, "excluded"), TestStatus::Ignored);
    run.tests.clear();
    run.nextest(
        "empty selection",
        &Nextest {
            args: vec!["--offline".into(), "-E".into(), "none()".into()],
            allow_no_tests: true,
            env: target_env.clone(),
            ..Nextest::default()
        },
    )
    .unwrap();
    assert_eq!(run.tests.len(), 0);
    assert!(
        run.summary(Duration::ZERO, None, &BaseFailures::new())
            .contains("no outcomes reported")
    );
}

#[test]
fn a_changed_selection_error_fails_the_recorded_run() {
    let fixture = tempfile::tempdir().unwrap();
    let mut run = Run::unrecorded("selection", "test", &[]);
    run.root = fixture.path().into();
    assert!(
        run.select_tests(
            "test",
            Nextest {
                args: vec!["--base".into(), "does-not-exist".into()],
                ..Nextest::default()
            },
        )
        .is_err()
    );
    assert!(run.failure.as_ref().unwrap().contains("selection"));
}

#[test]
fn an_empty_affected_selection_skips_fixtures_and_cargo() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    for args in [
        &["init", "-b", "master"][..],
        &["add", "Cargo.toml"],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "initial",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
    }
    let mut run = Run::unrecorded("selection", "test", &[]);
    run.root = root.into();
    run.tree = Tree::observe(root);
    run.nextest_with(
        "test",
        &Nextest {
            args: vec!["--base=HEAD".into()],
            ..Nextest::default()
        },
        || panic!("nothing to build or execute"),
        &["nextest", "run"],
        |_| panic!("empty selections must not prepare fixtures"),
    )
    .unwrap();
    assert_eq!(run.finish(), ExitCode::SUCCESS);
}

#[test]
fn native_package_selection_builds_dependencies_without_unrelated_test_targets() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = ['selected', 'helper', 'unrelated']\nresolver = '3'\n",
    )
    .unwrap();
    for (name, dependencies, source) in [
        (
            "selected",
            "[dependencies]\nhelper = { path = '../helper' }\n",
            "#[test] fn selected_read() { assert_eq!(helper::value(), 42); }\n#[test] fn selected_write() { assert_eq!(helper::value(), 42); }\n#[test] #[ignore] fn selected_ignored() {}\n",
        ),
        (
            "helper",
            "",
            "pub fn value() -> u32 { 42 }\n#[test] fn helper_test() {}\n",
        ),
        (
            "unrelated",
            "",
            "compile_error!(\"unrelated package must not build\");\n",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2024'\n{dependencies}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), source).unwrap();
    }
    let target = root.join("build");
    let execute = |args: &[&str]| {
        let mut run = Run::unrecorded("package-selection", "test", &[]);
        run.root = root.into();
        run.tree = Tree::observe(root);
        run.target = Some(target.clone());
        let result = run.nextest(
            "test",
            &Nextest {
                args: std::iter::once("--offline")
                    .chain(args.iter().copied())
                    .map(str::to_owned)
                    .collect(),
                env: vec![("CARGO_TARGET_DIR".into(), target.display().to_string())],
                ..Nextest::default()
            },
        );
        (run, result)
    };
    // The former product caller converted -p to this execution-only filter.
    // Its unrelated compiler failure is the independent build-scope oracle.
    for args in [
        vec!["--workspace", "-E", "package(=selected)"],
        vec!["--workspace"],
    ] {
        let (run, result) = execute(&args);
        assert!(result.is_err(), "{args:?} must build the broken package");
        assert!(run.tests.is_empty());
        assert_eq!(run.stages.last().unwrap().name, "test build");
        assert!(!run.stages.last().unwrap().ok);
        assert!(run.diagnostics.iter().any(|diagnostic| {
            diagnostic.package == "unrelated"
                && diagnostic.text.contains("unrelated package must not build")
        }));
    }
    let statuses = |run: &Run| {
        let mut outcomes: Vec<_> = run
            .tests
            .iter()
            .map(|test| (test.name.clone(), test.status.as_str().to_owned()))
            .collect();
        outcomes.sort();
        outcomes
    };
    let expected = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, status)| ((*name).to_owned(), (*status).to_owned()))
            .collect::<Vec<_>>()
    };
    let selected = expected(&[
        ("selected_ignored", "ignored"),
        ("selected_read", "passed"),
        ("selected_write", "passed"),
    ]);
    let (run, result) = execute(&["-p", "selected"]);
    result.unwrap();
    assert_eq!(statuses(&run), selected);
    assert!(run.tests.iter().all(|test| test.binary == "selected"));
    assert!(run.stages.iter().all(|stage| stage.ok));
    // Nextest sees the native run options, and the report survives removal
    // of the scratch directory.
    let report = root.join("reports/selected.xml");
    fs::create_dir(root.join("reports")).unwrap();
    let mut run = Run::unrecorded("package-selection", "test", &[]);
    run.root = root.into();
    run.target = Some(target.clone());
    run.nextest(
        "test",
        &Nextest {
            args: [
                "--offline",
                "-p",
                "selected",
                "--partition",
                "hash:1/1",
                "--retries=1",
                "--no-fail-fast",
                "-j",
                "2",
                "--stress-count",
                "1",
                "--status-level",
                "fail",
            ]
            .map(str::to_owned)
            .to_vec(),
            env: vec![("CARGO_TARGET_DIR".into(), target.display().to_string())],
            junit: Some(report.clone()),
            ..Nextest::default()
        },
    )
    .unwrap();
    assert!(
        run.tests
            .iter()
            .any(|test| test.name == "selected_read" && test.status == TestStatus::Passed)
    );
    assert!(
        fs::read_to_string(&report)
            .unwrap()
            .contains("selected_read")
    );
    let (run, result) = execute(&["--workspace", "--exclude", "unrelated"]);
    result.unwrap();
    let mut workspace = expected(&[("helper_test", "passed")]);
    workspace.extend(selected);
    assert_eq!(statuses(&run), workspace);

    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    fs::write(root.join(".gitignore"), "/build/\n/target/\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Synthetic",
        "-c",
        "user.email=synthetic@example.invalid",
        "commit",
        "-qm",
        "baseline",
    ]);
    fs::write(
        root.join("helper/src/lib.rs"),
        "pub fn value() -> u32 { 40 + 2 }\n#[test] fn helper_test() {}\n",
    )
    .unwrap();
    let (run, result) = execute(&[
        "--package=selected",
        "--base=HEAD",
        "-E",
        "test(selected_read)",
    ]);
    result.unwrap();
    assert_eq!(
        statuses(&run),
        expected(&[
            ("selected_ignored", "ignored"),
            ("selected_read", "passed"),
            ("selected_write", "filtered"),
        ])
    );
}

#[test]
fn tests_keep_state_in_a_directory_of_their_own() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"devkit-state-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n").unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "#[test] fn records_state_home() { let home = std::env::var(\"XDG_STATE_HOME\").unwrap(); assert!(std::path::Path::new(&home).is_dir()); std::fs::write(std::env::var(\"STATE_PROBE\").unwrap(), home).unwrap(); }\n",
    )
    .unwrap();
    let target = root.join("target");
    let probe = root.join("state-home");
    let foreign = root.join("caller-state");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join("keep"), "caller-owned").unwrap();
    let mut run = Run::unrecorded("devkit-state-probe", "test", &[]);
    run.root = root.into();
    run.target = Some(target.clone());
    run.nextest(
        "test",
        &Nextest {
            args: vec!["--offline".into()],
            env: vec![
                ("CARGO_TARGET_DIR".into(), target.display().to_string()),
                ("STATE_PROBE".into(), probe.display().to_string()),
                ("XDG_STATE_HOME".into(), foreign.display().to_string()),
            ],
            ..Nextest::default()
        },
    )
    .unwrap();
    let home = PathBuf::from(fs::read_to_string(&probe).unwrap());
    assert_ne!(
        Some(home.as_os_str()),
        env::var_os("XDG_STATE_HOME").as_deref()
    );
    assert_ne!(home, foreign);
    assert!(!home.exists(), "the run removes its tests' state directory");
    assert_eq!(
        fs::read_to_string(foreign.join("keep")).unwrap(),
        "caller-owned"
    );
}

#[test]
fn concurrent_runs_share_build_artifacts_but_never_reports_or_configuration() {
    use std::sync::{Arc, Barrier};
    let fixture = tempfile::tempdir().unwrap();
    let target = fixture.path().join("shared-target");
    let shared = fixture.path().join("coordination");
    fs::create_dir_all(target.join("nextest/default")).unwrap();
    fs::create_dir(&shared).unwrap();
    let old_report = target.join("nextest/default/devkit-junit.xml");
    let old_config = target.join("devkit-nextest.toml");
    fs::write(&old_report, "preceding report").unwrap();
    fs::write(&old_config, "preceding configuration").unwrap();
    let gate = Arc::new(Barrier::new(2));
    let runs = std::thread::scope(|threads| {
        let handles: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|label| {
                let root = fixture.path().to_path_buf();
                let target = target.clone();
                let shared = shared.clone();
                let gate = gate.clone();
                threads.spawn(move || {
                    let mut run = Run::unrecorded("report-fixture", "test", &[]);
                    run.root = root;
                    run.nextest_with(
                        "test",
                        &Nextest {
                            env: vec![("CARGO_TARGET_DIR".into(), target.display().to_string())],
                            ..Nextest::default()
                        },
                        || {
                            // Both configurations exist before either peer reads one.
                            gate.wait();
                            let mut command = Command::new("sh");
                            command
                                .args([
                                    "-c",
                                    r#"[ -n "$DEVKIT_REPORT_LABEL" ] || exit 1
printf '%s\n' '{"reason":"build-finished","success":true}'
config=''
for argument in "$@"; do
    if [ "$config" = next ]; then export DEVKIT_REPORT_CONFIG="${argument#devkit:}"; break; fi
    [ "$argument" = --tool-config-file ] && config=next
done
exec "$DEVKIT_REPORT_FIXTURE" --exact run::nextest_tests::concurrent_report_child --nocapture"#,
                                    "fake-cargo",
                                ])
                                .env("DEVKIT_REPORT_FIXTURE", env::current_exe().unwrap())
                                .env("DEVKIT_REPORT_SHARED", &shared);
                            command
                        },
                        &["nextest", "run"],
                        |_| Ok(vec![("DEVKIT_REPORT_LABEL".into(), label.into())]),
                    )
                    .unwrap();
                    (label, run)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (label, run) in runs {
        assert_eq!(run.tests.len(), 1);
        assert_eq!(run.tests[0].name, label);
        assert_eq!(run.tests[0].status, TestStatus::Passed);
        assert!(run.stages.iter().all(|stage| stage.ok));
    }
    let assigned = |label: &str| -> PathBuf {
        serde_json::from_slice(&fs::read(shared.join(format!("{label}.path"))).unwrap()).unwrap()
    };
    let one = assigned("one");
    let two = assigned("two");
    assert_ne!(one, two);
    assert!(
        !one.parent().unwrap().exists(),
        "imported report scratch is removed"
    );
    assert!(!two.parent().unwrap().exists());
    assert_eq!(fs::read_to_string(old_report).unwrap(), "preceding report");
    assert_eq!(
        fs::read_to_string(old_config).unwrap(),
        "preceding configuration"
    );
}

#[test]
fn concurrent_report_child() {
    let Some(label) = env::var_os("DEVKIT_REPORT_LABEL") else {
        return;
    };
    let label = label.to_str().unwrap();
    let shared = PathBuf::from(env::var_os("DEVKIT_REPORT_SHARED").unwrap());
    let config = fs::read_to_string(env::var_os("DEVKIT_REPORT_CONFIG").unwrap()).unwrap();
    let path: PathBuf = serde_json::from_str(
        config
            .lines()
            .find_map(|line| line.strip_prefix("path = "))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        shared.join(format!("{label}.path")),
        serde_json::to_vec(&path).unwrap(),
    )
    .unwrap();
    let wait = |name: &str| {
        while !shared.join(name).exists() {
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    if label == "two" {
        wait("one.written");
    }
    fs::write(path, format!(r#"<testsuites tests="1"><testsuite name="isolated"><testcase name="{label}" classname="synthetic" time="0"/></testsuite></testsuites>"#)).unwrap();
    fs::write(shared.join(format!("{label}.written")), "ready").unwrap();
    if label == "one" {
        wait("two.written");
    }
}

#[test]
fn a_failing_case_cannot_skip_declaration_validation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[workspace]\n[package]\nname='engine'\nversion='0.1.0'\nedition='2024'\n[package.metadata.devkit.read-by-tests]\n'cases'=['missing_reader']\n").unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "#[test] fn actual_reader() { panic!(\"fixture\"); }",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "/target/\n/Cargo.lock\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
    }
    let options = Nextest {
        args: vec!["--offline".into()],
        env: vec![(
            "CARGO_TARGET_DIR".into(),
            root.join("target").display().to_string(),
        )],
        ..Nextest::default()
    };
    for valid in [false, true] {
        if valid {
            let manifest = root.join("Cargo.toml");
            fs::write(
                &manifest,
                fs::read_to_string(&manifest)
                    .unwrap()
                    .replace("missing_reader", "actual_reader"),
            )
            .unwrap();
        }
        let mut run = Run::unrecorded("engine", "check", &[]);
        run.root = root.into();
        run.tree = Tree::observe(root);
        run.nextest("test", &options).unwrap();
        assert!(
            run.tests
                .iter()
                .any(|test| test.status == TestStatus::Failed)
        );
        let result = run.step("readers", |run| {
            crate::select::Workspace::read(root)?.check_input_readers(&run.tests)?;
            Ok(())
        });
        if valid {
            result.unwrap();
            assert_eq!(run.finish(), ExitCode::from(100));
        } else {
            assert!(result.unwrap_err().to_string().contains("missing_reader"));
            assert_eq!(run.finish(), ExitCode::FAILURE);
        }
    }
}
