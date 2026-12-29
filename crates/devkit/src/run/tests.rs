use super::*;

#[test]
fn run_result_uses_reported_tests_and_leaves_unknown_source_unverified() {
    let dir = tempfile::tempdir().unwrap();
    let mut run = Run::unrecorded("fixture", "test", &["-p".into(), "fixture".into()]);
    run.root = dir.path().into();
    run.tree = Tree::observe(&run.root);
    run.job_id = Some("fixture-job".into());
    assert!(run.result_json(None)["tests"].is_null());
    run.test_reported = true;
    assert_eq!(run.result_json(None)["tests"]["passed"], 0);
    run.tests.extend(
        [
            ("selected", TestStatus::Passed),
            ("excluded", TestStatus::Filtered),
            ("ignored", TestStatus::Ignored),
            ("another", TestStatus::Passed),
            ("rerun", TestStatus::Flaky),
            ("unsupported", TestStatus::Skipped),
        ]
        .map(|(name, status)| TestOutcome {
            binary: "fixture".into(),
            name: name.into(),
            status,
            duration: Duration::ZERO,
            output: Some("test output belongs in logs".into()),
        }),
    );
    let result = run.result_json(None);
    assert_eq!(result["checkout"], dir.path().display().to_string());
    assert_eq!(result["head"], Value::Null);
    assert_eq!(result["git_tree"], Value::Null);
    assert_eq!(result["clean"], Value::Null);
    assert!(result["observation_error"].is_string());
    assert_eq!(result["job_id"], "fixture-job");
    assert_eq!(result["args"], serde_json::json!(["-p", "fixture"]));
    assert_eq!(result["status"], "passed");
    assert_eq!(result["run_id"], Value::Null);
    assert_eq!(
        result["tests"],
        serde_json::json!({
            "passed": 2, "failed": 0, "flaky": 1,
            "ignored": 1, "filtered": 1, "skipped": 1
        })
    );
}

#[cfg(feature = "history")]
#[test]
fn run_result_only_names_history_after_finish_commits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let store = crate::history::Store::open_at(&path).unwrap();
    let mut run = Run::unrecorded("fixture", "test", &[]);
    let id = store.begin(&run).unwrap();
    run.record = Some((store, id));
    let recorded = run.finish_history(Duration::ZERO);
    assert_eq!(run.result_json(recorded)["run_id"], id);

    let store = crate::history::Store::open_at(&path).unwrap();
    assert_eq!(store.run(id).unwrap().unwrap().status, "passed");
    store
        .connection()
        .execute_batch(
            "CREATE TRIGGER refuse_finish BEFORE UPDATE ON runs
         BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
        )
        .unwrap();
    let id = store.begin(&run).unwrap();
    run.record = Some((store, id));
    let recorded = run.finish_history(Duration::ZERO);
    let result = run.result_json(recorded);
    assert!(result["run_id"].is_null());
    assert_eq!(result["status"], "passed");
    let store = crate::history::Store::open_at(&path).unwrap();
    assert_eq!(store.run(id).unwrap().unwrap().status, "running");
}

#[test]
fn package_names_from_ids() {
    assert_eq!(package_name("path+file:///x/xtask#0.1.0"), "xtask");
    assert_eq!(
        package_name("path+file:///x/crates/model#polylogue-model@0.1.0"),
        "polylogue-model"
    );
    assert_eq!(
        package_name("registry+https://example.org/index#serde@1.0.0"),
        "serde"
    );
}

#[test]
fn ansi_is_stripped() {
    assert_eq!(
        strip_ansi("\u{1b}[1m\u{1b}[91merror\u{1b}[0m: x"),
        "error: x"
    );
}

#[test]
fn diagnostics_keep_warnings_and_errors_only() {
    let message: Value = serde_json::json!({
        "reason": "compiler-message",
        "package_id": "path+file:///x/crates/a#a@0.1.0",
        "message": {
            "level": "warning",
            "code": {"code": "unused_variables"},
            "rendered": "warning: unused",
            "spans": [{"is_primary": true, "file_name": "src/lib.rs", "line_start": 3}]
        }
    });
    let d = diagnostic(&message).unwrap();
    assert_eq!(
        (d.package.as_str(), d.line, d.code.as_deref()),
        ("a", Some(3), Some("unused_variables"))
    );
    let mut note = message.clone();
    note["message"]["level"] = "note".into();
    assert!(diagnostic(&note).is_none());
}

#[test]
fn a_reported_failure_fails_the_run_whatever_the_runner_exit() {
    let mut run = Run::unrecorded("fixture", "test", &[]);
    let outcome = |name: &str, status| TestOutcome {
        binary: "fixture".into(),
        name: name.into(),
        status,
        duration: Duration::ZERO,
        output: None,
    };
    let report = run.step("test report", |run| {
        run.report_tests(vec![
            outcome("passes", TestStatus::Passed),
            outcome("fails", TestStatus::Failed),
        ])
    });
    assert!(report.is_err());
    assert_eq!(
        run.failure.as_deref(),
        Some("test report: 1 reported tests failed")
    );
    assert_eq!(run.result_json(None)["status"], "failed");

    let mut passing = Run::unrecorded("fixture", "test", &[]);
    let report = passing.step("test report", |run| {
        run.report_tests(vec![outcome("passes", TestStatus::Passed)])
    });
    assert!(report.is_ok() && passing.failure.is_none());
}

#[test]
fn a_report_step_counts_only_its_own_failures() {
    let mut run = Run::unrecorded("fixture", "test", &[]);
    let outcome = |status| TestOutcome {
        binary: "fixture".into(),
        name: "a test".into(),
        status,
        duration: Duration::ZERO,
        output: None,
    };
    let first = run.report_tests(vec![outcome(TestStatus::Failed)]);
    assert_eq!(first.unwrap_err().to_string(), "1 reported tests failed");
    // A later step whose own tests all passed is not failed by the earlier one.
    assert!(run.report_tests(vec![outcome(TestStatus::Passed)]).is_ok());
}

#[cfg(feature = "history")]
#[test]
fn run_without_progress_is_stopped_as_stalled() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::history::Store::open_at(&dir.path().join("runs.db")).unwrap();
    let mut run = Run::unrecorded("fixture", "check", &[]);
    let id = store.begin(&run).unwrap();
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"
        printf '%s\n' '{"reason":"compiler-artifact","package_id":"demo"}'
        sleep 30 & wait
    "#,
    ]);
    let began = Instant::now();
    run.step("compile", |run| {
        run.capture_build(&mut command, None, Duration::from_millis(300))
    })
    .unwrap_err();
    assert!(began.elapsed() < Duration::from_secs(10));
    store.finish(id, &run, began.elapsed()).unwrap();
    let row = store.run(id).unwrap().unwrap();
    assert_eq!(row.status, "stalled");
    let failure = row.failure.unwrap();
    assert!(failure.contains("compile: build stalled"));
    assert!(failure.contains("compiler-artifact demo"));
    assert!(failure.contains("running tests: none"));
    assert_eq!(run.result_json(Some(id))["status"], "failed");
}

#[test]
fn build_deadline_ends_before_nextest_runs() {
    let mut run = Run::unrecorded("fixture", "test", &[]);
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"
        printf '%s\n' '{"reason":"build-finished","success":true}'
        sleep 0.6
    "#,
    ]);
    let mut finish = None;
    run.capture_build(&mut command, Some(&mut finish), Duration::from_millis(300))
        .unwrap();
    assert!(finish.is_some());
}

#[test]
fn an_error_inside_a_library_macro_names_the_calling_line() {
    let message = serde_json::json!({"package_id": "path+file:///x/a#a@0.1.0", "message": {
        "level": "error", "code": null, "rendered": "error: mismatched",
        "spans": [{"is_primary": true, "file_name": "/toolchain/macros.rs", "line_start": 46,
            "expansion": {"span": {"file_name": "src/lib.rs", "line_start": 9, "expansion": null}}}]}});
    let d = diagnostic(&message).unwrap();
    assert_eq!((d.file.as_deref(), d.line), (Some("src/lib.rs"), Some(9)));
}

#[test]
fn a_cargo_error_that_is_no_compiler_message_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/lib.rs"), "").unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\n[workspace]\n",
    )
    .unwrap();
    let mut run = Run::unrecorded("fixture", "compile", &[]);
    run.root = dir.path().into();
    let failure = run
        .cargo("compile", &["check", "--offline", "-p", "absent"])
        .unwrap_err()
        .to_string();
    assert!(failure.contains("exit status: 101: error:"), "{failure}");
    assert!(failure.contains("absent"), "{failure}");
}

#[test]
fn builds_separate_fresh_units_from_compiled_ones() {
    let mut build = Build::default();
    for fresh in [true, false] {
        build.add(
            &serde_json::json!({"package_id": "path+file:///x/a#a@0.1.0", "fresh": fresh,
            "target": {"name": "a_lib", "kind": ["lib"]}, "profile": {"test": true}}),
        );
    }
    assert_eq!(build.fresh, 1);
    assert_eq!(
        build.rebuilt,
        [serde_json::json!(["a", "a_lib", "lib", true])]
    );
}

#[test]
fn build_jobs_becomes_cargos_jobs_before_the_separator() {
    assert_eq!(
        cargo_arguments(
            [
                "-p",
                "a",
                "--build-jobs",
                "2",
                "--build-jobs=3",
                "--",
                "--build-jobs"
            ]
            .into_iter()
        ),
        ["-p", "a", "--jobs", "2", "--jobs=3", "--", "--build-jobs"]
    );
}

#[cfg(feature = "history")]
#[test]
fn the_first_compiler_error_of_a_build_is_timed() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::history::Store::open_at(&dir.path().join("runs.db")).unwrap();
    let mut run = Run::unrecorded("fixture", "compile", &[]);
    let id = store.begin(&run).unwrap();
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"
        say() { printf '{"reason":"compiler-message","package_id":"demo","message":{"level":"%s","rendered":"%s","spans":[]}}\n' "$1" "$2"; }
        say warning early; sleep 0.2; say error first; sleep 0.4; say error second; exit 101
    "#,
    ]);
    run.capture_cargo_json("compile", &mut command, None)
        .unwrap_err();
    let after = run.builds[0].first_error.unwrap();
    assert!(
        after >= Duration::from_millis(200) && after < Duration::from_millis(600),
        "{after:?}"
    );
    store.finish(id, &run, Duration::from_secs(1)).unwrap();
    assert_eq!(
        store.builds(id).unwrap()[0]["first_error_ms"],
        after.as_millis() as u64
    );
    let summary = run.summary(Duration::ZERO, None, &BaseFailures::new());
    assert!(summary.contains(", first error after 0."), "{summary}");
}

#[test]
fn lint_and_drift_do_not_hide_test_results_or_allow_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join(".gitignore"), "/target/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\n[package]\nname='probe'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"probe\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let source = root.join("src/lib.rs");
    fs::write(
        &source,
        "pub fn value() -> u8 { return 1; }\n#[test] fn reads() { assert_eq!(value(), 2); }",
    )
    .unwrap();
    assert!(
        Command::new("git")
            .current_dir(root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    let env = vec![(
        "CARGO_TARGET_DIR".into(),
        root.join("target").display().to_string(),
    )];
    let start = |command| {
        let mut run = Run::unrecorded("probe", command, &[]);
        run.root = root.to_owned();
        run.tree = Tree::observe(root);
        run
    };
    let mut run = start("check");
    run.validate(|run| run.step("generated files", |_| Err("drift".into())))
        .unwrap();
    run.clippy(&[], &env).unwrap();
    assert!(
        run.diagnostics
            .iter()
            .any(|d| d.code.as_deref() == Some("clippy::needless_return"))
    );
    run.nextest(
        "test",
        &Nextest {
            env: env.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        run.tests
            .iter()
            .any(|t| t.name == "reads" && t.status == TestStatus::Failed)
    );
    let failure = run.failure.as_deref().unwrap();
    assert!(
        failure.contains("generated files: drift") && failure.contains("clippy: "),
        "{failure}"
    );
    assert_eq!(run.finish(), ExitCode::FAILURE);

    assert!(start("lint").clippy(&[], &env).is_err());
    fs::write(source, "pub fn value() -> u8 { false }").unwrap();
    assert!(start("check").clippy(&[], &env).is_err());
}
