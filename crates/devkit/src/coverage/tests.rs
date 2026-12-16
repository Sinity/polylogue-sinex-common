use super::*;
#[test]
fn regions_use_the_functions_own_file_indices() {
    let report = json!({"data":[{"functions":[{"filenames":["second.rs","first.rs"],"regions":[[1,2,3,4,5,1,0,0]]}]}]});
    let mapped = regions(&report).unwrap();
    assert_eq!(mapped[0]["file"], "first.rs");
    assert_eq!(mapped[0]["end_line"], 3);
    assert!(
        regions(&json!({"data":[{"functions":[{"filenames":[],"regions":[[1,2,3,4,5,0]]}]}]}))
            .is_err()
    );
}
#[test]
fn reports_keep_package_selection_and_drop_test_filters() {
    let args = [
        "-p",
        "chosen",
        "-E",
        "test(example)",
        "--all-features",
        "--",
        "--package=ignored",
    ]
    .map(str::to_owned);
    assert_eq!(
        report_args(&args).unwrap(),
        ["-p", "chosen", "--all-features"]
    );
}
#[test]
fn invalid_threshold_and_reused_output_fail_before_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut run = Run::unrecorded("demo", "coverage", &[]);
    let mut options = Coverage {
        output: dir.path().into(),
        format: "json".into(),
        threshold: Some(f64::NAN),
        args: vec![],
    };
    assert!(
        execute(&mut run, &options, &[])
            .unwrap_err()
            .contains("threshold")
    );
    // An error outside any step still fails a caller that drops it.
    assert!(
        run.failure
            .as_deref()
            .is_some_and(|f| f.contains("threshold"))
    );
    options.threshold = None;
    fs::write(dir.path().join("coverage.json"), "{}").unwrap();
    assert!(
        execute(&mut run, &options, &[])
            .unwrap_err()
            .contains("already used")
    );
}

fn fake_report(
    script: &str,
    format: &str,
    threshold: Option<f64>,
) -> (tempfile::TempDir, Result<(), String>, Run) {
    let dir = tempfile::tempdir().unwrap();
    let options = Coverage {
        output: dir.path().join("output"),
        format: format.into(),
        threshold,
        args: vec![
            "-p".into(),
            "selected".into(),
            "-E".into(),
            "test(chosen)".into(),
            "--".into(),
            "chosen".into(),
        ],
    };
    let mut run = Run::unrecorded("demo", "coverage", &[]);
    let result = execute_with(&mut run, &options, &[], || {
        let mut command = std::process::Command::new("sh");
        let script = format!(
            r#"if [ "$1" = llvm-cov ] && [ "$2" = nextest ]; then
            case " $* " in *' --no-run '*) exit 9;; esac
            no_tests=''
            for argument in "$@"; do
                [ "$argument" = --no-tests=fail ] && no_tests=yes
                if [ "$argument" = -- ]; then [ "$no_tests" = yes ] || exit 8; break; fi
            done
            config=''
            for argument in "$@"; do
                if [ "$config" = next ]; then export DEVKIT_REPORT_CONFIG="${{argument#devkit:}}"; break; fi
                [ "$argument" = --tool-config-file ] && config=next
            done
            printf '%s\n' '{{"reason":"build-finished","success":true}}'
            "$DEVKIT_REPORT_FIXTURE" --exact coverage::tests::nextest_report --nocapture
            exit $?
        fi
        {script}"#
        );
        command
            .args(["-c", &script, "fake-cargo"])
            .env("DEVKIT_REPORT_FIXTURE", std::env::current_exe().unwrap());
        command
    });
    (dir, result, run)
}
#[test]
fn failed_missing_and_malformed_reports_never_succeed() {
    assert!(
        fake_report("exit 9", "json", None)
            .1
            .unwrap_err()
            .contains("exited")
    );
    assert!(
        fake_report("exit 0", "json", None)
            .1
            .unwrap_err()
            .contains("coverage report")
    );
    let script = r#"while [ "$#" -gt 0 ]; do if [ "$1" = --output-path ]; then shift; printf '%s' invalid > "$1"; fi; shift; done"#;
    assert!(fake_report(script, "json", None).1.is_err());
}
#[test]
fn coverage_below_threshold_fails() {
    // The fake tool writes a report with a 50% line total and, like cargo
    // llvm-cov, fails a threshold above that total.
    let script = r#"case " $* " in *' --fail-under-lines '*)
        for argument in "$@"; do threshold_next=$found; [ "$argument" = --fail-under-lines ] && found=yes; [ "$threshold_next" = yes ] && { [ "${argument%.*}" -le 50 ]; exit $?; }; done;;
    esac
    while [ "$#" -gt 0 ]; do if [ "$1" = --output-path ]; then shift; printf '%s' '{"data":[{"totals":{"lines":{"count":10,"covered":5,"percent":50.0}},"functions":[{"filenames":["synthetic.rs"],"regions":[[1,1,10,1,5,0,0,0]]}]}]}' > "$1"; fi; shift; done"#;
    let (dir, result, run) = fake_report(script, "json", Some(40.0));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(run.tests.len(), 1);
    assert_eq!(run.tests[0].name, "chosen");
    assert_eq!(run.tests[0].status, crate::TestStatus::Passed);
    for stage in [
        "coverage selection",
        "coverage build",
        "coverage",
        "coverage report",
        "coverage JSON",
    ] {
        assert!(
            run.stages.iter().any(|item| item.name == stage && item.ok),
            "{stage}"
        );
    }
    let summary: Value =
        serde_json::from_slice(&fs::read(dir.path().join("output/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["args"][1], "selected");
    assert_eq!(summary["line_percent"], 50.0);
    assert!(
        run.stages
            .iter()
            .any(|item| item.name == "coverage threshold" && item.ok)
    );
    // A failing tool with coverage above the threshold is a command error.
    let broken = format!(
        r#"case " $* " in *' --fail-under-lines '*) exit 19;; esac
{script}"#
    );
    let error = fake_report(&broken, "json", Some(40.0)).1.unwrap_err();
    assert!(error.contains("exited with exit status: 19"), "{error}");
    let (_, result, run) = fake_report(script, "json", Some(60.0));
    assert_eq!(result.unwrap_err(), "line coverage 50.00% below 60%");
    assert!(
        run.stages
            .iter()
            .any(|item| item.name == "coverage threshold" && !item.ok)
    );
    assert!(
        fake_report(script, "html", None)
            .1
            .unwrap_err()
            .contains("report missing")
    );
}

#[test]
fn nextest_report() {
    let Some(config) = std::env::var_os("DEVKIT_REPORT_CONFIG") else {
        return;
    };
    let config = fs::read_to_string(config).unwrap();
    let path: PathBuf = serde_json::from_str(
        config
            .lines()
            .find_map(|line| line.strip_prefix("path = "))
            .unwrap(),
    )
    .unwrap();
    fs::write(path, r#"<testsuites tests="1"><testsuite name="coverage"><testcase name="chosen" classname="selected" time="0"/></testsuite></testsuites>"#).unwrap();
}

#[test]
fn concurrent_coverage_reserves_its_output_before_starting_a_tool() {
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("output");
    fs::create_dir(&output).unwrap();
    fs::write(output.join("keep"), "caller-owned").unwrap();
    let gate = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let results = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let output = output.clone();
                let gate = gate.clone();
                let started = started.clone();
                threads.spawn(move || {
                    let mut run = Run::unrecorded("demo", "coverage", &[]);
                    let options = Coverage {
                        output,
                        format: "json".into(),
                        threshold: None,
                        args: vec![],
                    };
                    gate.wait();
                    execute_with(&mut run, &options, &[], || {
                        started.fetch_add(1, Ordering::SeqCst);
                        std::process::Command::new("/synthetic/missing-coverage-command")
                    })
                    .unwrap_err()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        results
            .iter()
            .filter(|error| error.contains("already used"))
            .count(),
        1
    );
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert!(
        output.join(RESERVATION).is_file(),
        "a spawn failure retains its owned output"
    );
    assert!(!output.join("coverage.json").exists());
    assert_eq!(
        fs::read_to_string(output.join("keep")).unwrap(),
        "caller-owned"
    );
}
