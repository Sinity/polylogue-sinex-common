use super::*;

fn verdict(status: &str, failure: &str, stage: Option<&str>, failed_tests: usize) -> Kind {
    classify(&Evidence {
        status,
        failure,
        stage,
        failed_tests,
        errors: &[],
    })
    .0
}

fn error(text: &str) -> DiagnosticRow {
    DiagnosticRow {
        package: "store".into(),
        level: "error".into(),
        code: None,
        file: Some("src/lib.rs".into()),
        line: Some(3),
        text: text.into(),
    }
}

/// Failures as real runs of both products recorded them.
#[test]
fn recorded_failures_have_the_kind_that_decided_them() {
    let nextest = |status: i32| format!("`cargo nextest run` exited with exit status: {status}");
    for (failure, stage, failed_tests, expected) in [
        (format!("test: {}", nextest(100)), "test", 2, Kind::Test),
        (
            format!("test: {}", nextest(100)),
            "test",
            0,
            Kind::MissingEvidence,
        ),
        (format!("test: {}", nextest(4)), "test", 0, Kind::Selection),
        (
            format!("test build: {}", nextest(94)),
            "test build",
            0,
            Kind::Selection,
        ),
        (
            format!("test build: {}", nextest(101)),
            "test build",
            0,
            Kind::MissingEvidence,
        ),
        (
            "compile: `cargo check` exited with exit status: 101: error: package ID specification `x` did not match any packages".into(),
            "compile",
            0,
            Kind::Selection,
        ),
        (
            "compile: `cargo check` exited with exit status: 101: error: failed to parse manifest at `/w/Cargo.toml`".into(),
            "compile",
            0,
            Kind::Build,
        ),
        (
            "fmt: `cargo fmt` exited with exit status: 1".into(),
            "fmt",
            0,
            Kind::Lint,
        ),
        (
            "database: schema bootstrap: sinex-schema apply failed: exit status: 1".into(),
            "database",
            0,
            Kind::Environment,
        ),
        (
            "test: `cargo nextest run` exited with signal: 9 (SIGKILL)".into(),
            "test",
            0,
            Kind::Infrastructure,
        ),
        (
            "test setup: /tmp/x: No space left on device (os error 28)".into(),
            "test setup",
            0,
            Kind::Infrastructure,
        ),
        (
            "boundaries: forbidden dependency: a -> b".into(),
            "boundaries",
            0,
            Kind::Check,
        ),
    ] {
        assert_eq!(
            verdict("failed", &failure, Some(stage), failed_tests),
            expected,
            "{failure}"
        );
    }
    assert_eq!(
        verdict(
            "failed",
            "checkout changed or could not be observed consistently during the run",
            None,
            0
        ),
        Kind::SourceChanged
    );
    assert_eq!(verdict("failed", "", None, 0), Kind::MissingEvidence);
    assert_eq!(
        verdict("interrupted", "ended by SIGTERM during test build", None, 3),
        Kind::Cancelled
    );
    assert_eq!(verdict("interrupted", "", None, 0), Kind::Interrupted);
    assert_eq!(
        verdict("stalled", "compile: build stalled", Some("compile"), 0),
        Kind::Stalled
    );
}

#[test]
fn compiler_errors_are_the_codes_unless_the_machine_caused_them() {
    let kind = |stage, text: &str| {
        classify(&Evidence {
            status: "failed",
            failure: "x: `cargo clippy` exited with exit status: 101",
            stage: Some(stage),
            failed_tests: 0,
            errors: &[error(text)],
        })
        .0
    };
    assert_eq!(kind("clippy", "error: unused"), Kind::Lint);
    assert_eq!(kind("test build", "error[E0308]: mismatched"), Kind::Build);
    assert_eq!(
        kind(
            "test build",
            "error: linking with `cc` failed\nmold: No space left on device"
        ),
        Kind::Infrastructure
    );
}

#[test]
fn a_test_excerpt_starts_at_the_panic() {
    let output = "noise\nthread 't' panicked at src/a.rs:4:5:\nassertion failed\n  left: <6>\nnote: run with `RUST_BACKTRACE=1`\n";
    let (lines, cut) = excerpt(output);
    assert_eq!(
        lines,
        [
            "thread 't' panicked at src/a.rs:4:5:",
            "assertion failed",
            "  left: <6>"
        ]
    );
    assert!(cut);
    assert_eq!(excerpt("one\ntwo\n"), (vec!["one", "two"], false));
    let repeated = "thread 't' panicked at a.rs:1:2\n\nrunning 1 test\nthread 't' panicked at a.rs:1:2:\nassertion failed\n";
    assert_eq!(excerpt(repeated).0[1], "assertion failed");
    let long: String = (0..40).map(|n| format!("line {n}\n")).collect();
    assert_eq!(excerpt(&long).0.last(), Some(&"line 39"));
}

fn store_with(status: &str, args: &str, failure: Option<&str>) -> Store {
    let store = Store::open_at(Path::new(":memory:")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO runs(id,project,checkout,command,args,pid,started_ms,status,failure,job_id)
             VALUES(7,'demo','/elsewhere','test',?1,0,0,?2,?3,'job-1')",
            rusqlite::params![args, status, failure],
        )
        .unwrap();
    store
}

fn diagnose(store: &Store) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let run = store.run(7).unwrap().unwrap();
    serde_json::from_str(&why(store, &run, dir.path(), true, true).unwrap()).unwrap()
}

#[test]
fn failed_tests_rerun_by_run_id_within_the_original_scope() {
    let store = store_with(
        "failed",
        r#"["-p","store","--base","HEAD~2","--partition=hash:1/2","-E","test(a b)","--","--nocapture"]"#,
        Some("test: `cargo nextest run` exited with exit status: 100"),
    );
    store
        .connection()
        .execute_batch(
            "INSERT INTO stages VALUES (7,0,'test',50,0);
             INSERT INTO test_binaries VALUES (1,'store');
             INSERT INTO test_names VALUES (1,'writes');
             INSERT INTO test_results(run,binary,name,status,duration_ms) VALUES (7,1,1,'failed',4);",
        )
        .unwrap();
    let answer = diagnose(&store);
    assert_eq!(answer["kind"], "test");
    assert_eq!(
        answer["next"][0]["command"],
        "cargo xtask test -p store --failed 7 -- --nocapture"
    );
    assert_eq!(answer["failed_tests"][0]["name"], "writes");
}

#[test]
fn an_empty_selection_says_what_the_target_flag_hid() {
    let store = store_with(
        "failed",
        r#"["-p","xtask","--lib","-E","test(parses) | test(absent)"]"#,
        Some("test: `cargo nextest run` exited with exit status: 4"),
    );
    store
        .connection()
        .execute_batch(
            "INSERT INTO stages VALUES (7,0,'test',50,0);
             INSERT INTO test_names VALUES (1,'cli::parses');",
        )
        .unwrap();
    let answer = diagnose(&store);
    assert_eq!(answer["kind"], "selection");
    let details = answer["details"].to_string();
    assert!(details.contains("cli::parses"), "{details}");
    assert!(
        details.contains("no recorded test name contains"),
        "{details}"
    );
    assert!(details.contains("--lib leaves out"), "{details}");
    assert_eq!(
        answer["next"][0]["command"],
        "cargo xtask test -p xtask -E 'test(parses) | test(absent)'"
    );
}

#[test]
fn an_interrupted_run_names_its_last_stage_and_what_was_not_recorded() {
    let store = store_with("running", "[]", None);
    store
        .connection()
        .execute("INSERT INTO progress VALUES (7,'test build',0)", [])
        .unwrap();
    let answer = diagnose(&store);
    assert_eq!(answer["run"]["status"], "interrupted");
    assert_eq!(answer["kind"], "interrupted");
    assert_eq!(answer["stage"], "test build");
    assert!(answer["missing"].to_string().contains("job-1"));
    assert_eq!(answer["next"][0]["command"], "cargo xtask test");
}

#[test]
fn a_run_nobody_named_says_which_job_it_belongs_to() {
    let store = store_with("failed", "[]", Some("fmt: failed"));
    let run = store.run(7).unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let text = |chosen| why(&store, &run, dir.path(), chosen, false).unwrap();
    assert!(text(false).contains("the checkout's last, by job job-1"));
    let named = text(true);
    assert!(!named.contains("no run was named"), "{named}");
    assert!(named.contains("run by job job-1"), "{named}");
}

#[test]
fn a_failure_after_the_tests_names_the_validation_and_keeps_the_failed_cases() {
    let store = store_with("failed", "[]", Some("input readers: missing reader"));
    store.connection().execute_batch(
        "UPDATE runs SET command='check' WHERE id=7;
         INSERT INTO stages VALUES (7,0,'test',50,0),(7,1,'test report',1,1),(7,2,'input readers',1,0);
         INSERT INTO test_binaries VALUES (1,'engine');
         INSERT INTO test_names VALUES (1,'writes');
         INSERT INTO test_results(run,binary,name,status,duration_ms) VALUES (7,1,1,'failed',4);"
    ).unwrap();
    let answer = diagnose(&store);
    assert_eq!(answer["kind"], "check");
    assert_eq!(answer["stage"], "input readers");
    assert!(answer["cause"].as_str().unwrap().contains("missing reader"));
    assert_eq!(answer["failed_tests"][0]["name"], "writes");
}
