use super::*;
use crate::{Diagnostic, Stage, TestStatus, Tree, run::TestOutcome};

#[test]
fn a_run_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(&dir.path().join("runs.db")).unwrap();
    let mut run = Run::unrecorded("demo", "check", &[]);
    run.tree = Tree {
        head: Some("abc".into()),
        dirty: None,
        git_tree: Some("synthetic-tree".into()),
        observation_error: None,
    };
    let id = store.begin(&run).unwrap();
    run.stages.push(Stage {
        name: "test".into(),
        duration: Duration::from_millis(5),
        ok: false,
    });
    run.tests.push(TestOutcome {
        binary: "demo".into(),
        name: "fails".into(),
        status: TestStatus::Failed,
        duration: Duration::from_millis(7),
        output: Some("panicked at x".into()),
    });
    run.tests.push(TestOutcome {
        binary: "demo".into(),
        name: "passes".into(),
        status: TestStatus::Passed,
        duration: Duration::from_millis(1),
        output: None,
    });
    let warning = Diagnostic {
        package: "demo".into(),
        level: "warning".into(),
        code: None,
        file: Some("src/lib.rs".into()),
        line: Some(4),
        text: "warning: unused".into(),
    };
    run.diagnostics.push(warning.clone());
    run.diagnostics.push(warning);
    run.failure = Some("test: failed".into());
    store.finish(id, &run, Duration::from_millis(9)).unwrap();

    let row = store.run(id).unwrap().unwrap();
    assert_eq!((row.status.as_str(), row.duration_ms), ("failed", Some(9)));
    let failures = store.failures(id).unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].output.as_deref(), Some("panicked at x"));
    assert_eq!(store.diagnostics(id, Level::Warning).unwrap().len(), 2);
    assert!(store.diagnostics(id, Level::Error).unwrap().is_empty());
    let texts: i64 = store
        .conn
        .query_row("SELECT count(*) FROM diagnostic_texts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(texts, 1);
}

#[test]
fn a_running_run_reads_interrupted_once_its_process_or_boot_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(&dir.path().join("runs.db")).unwrap();
    let id = store.begin(&Run::unrecorded("demo", "test", &[])).unwrap();
    let status = |store: &Store| store.run(id).unwrap().unwrap().status;
    assert_eq!(status(&store), "running");
    // The same pid, but a process that started at another time.
    store
        .conn
        .execute(
            "UPDATE runs SET process_start = process_start + 1 WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(status(&store), "interrupted");
    store
        .conn
        .execute(
            "UPDATE runs SET process_start = process_start - 1, boot_id = 'an earlier boot' WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(status(&store), "interrupted");
    // Rows recorded before process identity was: the pid alone decides.
    store
        .conn
        .execute(
            "UPDATE runs SET boot_id = NULL, process_start = NULL WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(status(&store), "running");
    store
        .conn
        .execute("UPDATE runs SET pid = -1 WHERE id = ?1", [id])
        .unwrap();
    assert_eq!(status(&store), "interrupted");
}

/// Adds outcomes to a run through the production encoding, keeping the
/// run's earlier set entries.
pub(super) fn record_tests(store: &Store, run: i64, tests: &[(&str, &str, &str, u64)]) {
    let names = outcomes::Names::load(&store.conn).unwrap();
    let status = |text: &str| match text {
        "passed" => TestStatus::Passed,
        "failed" => TestStatus::Failed,
        "flaky" => TestStatus::Flaky,
        "ignored" => TestStatus::Ignored,
        "filtered" => TestStatus::Filtered,
        "skipped" => TestStatus::Skipped,
        other => panic!("unknown status {other}"),
    };
    let earlier: Vec<TestOutcome> = store
        .conn
        .query_row("SELECT tests FROM test_sets WHERE run = ?1", [run], |row| {
            row.get::<_, Vec<u8>>(0)
        })
        .optional()
        .unwrap()
        .map(|blob| outcomes::decode(&blob).unwrap())
        .unwrap_or_default()
        .into_iter()
        .map(|outcome| TestOutcome {
            binary: names.binary(outcome.binary).to_owned(),
            name: names.name(outcome.name).to_owned(),
            status: status(outcome.status),
            duration: Duration::from_millis(outcome.duration_ms as u64),
            output: None,
        })
        .collect();
    store
        .conn
        .execute("DELETE FROM test_sets WHERE run = ?1", [run])
        .unwrap();
    let mut all = earlier;
    all.extend(tests.iter().map(|(binary, name, text, ms)| TestOutcome {
        binary: (*binary).into(),
        name: (*name).into(),
        status: status(text),
        duration: Duration::from_millis(*ms),
        output: None,
    }));
    outcomes::insert(&store.conn, run, &all).unwrap();
}

#[test]
fn every_outcome_reads_back_with_its_status_and_duration() {
    let store = Store::open_at(Path::new(":memory:")).unwrap();
    let id = store.begin(&Run::unrecorded("demo", "test", &[])).unwrap();
    let mut run = Run::unrecorded("demo", "test", &[]);
    let expected = [
        ("suite", "a", TestStatus::Passed, 3, None),
        ("suite", "b", TestStatus::Ignored, 0, None),
        ("suite", "c", TestStatus::Filtered, 0, None),
        ("suite", "d", TestStatus::Failed, 70_000, Some("panicked")),
        ("suite@stress-1", "a", TestStatus::Passed, 300, None),
        ("other", "a", TestStatus::Flaky, 12, Some("retried")),
        ("other", "e", TestStatus::Skipped, 0, Some("reason")),
    ];
    for (binary, name, status, ms, output) in expected {
        run.tests.push(TestOutcome {
            binary: binary.into(),
            name: name.into(),
            status,
            duration: Duration::from_millis(ms),
            output: output.map(str::to_owned),
        });
    }
    store.finish(id, &run, Duration::from_millis(1)).unwrap();
    let names = outcomes::Names::load(&store.conn).unwrap();
    let mut read: Vec<_> = store
        .outcomes(id)
        .unwrap()
        .into_iter()
        .map(|o| {
            (
                names.binary(o.binary).to_owned(),
                names.name(o.name).to_owned(),
                o.status,
                o.duration_ms,
            )
        })
        .collect();
    read.sort();
    let mut wanted: Vec<_> = expected
        .iter()
        .map(|(b, n, s, ms, _)| ((*b).to_owned(), (*n).to_owned(), s.as_str(), *ms as i64))
        .collect();
    wanted.sort();
    assert_eq!(read, wanted);
    assert_eq!(
        store.test_counts(id).unwrap(),
        [
            ("failed", 1),
            ("filtered", 1),
            ("flaky", 1),
            ("ignored", 1),
            ("passed", 2),
            ("skipped", 1)
        ]
        .map(|(s, n)| (s.to_owned(), n))
    );
    let failures = store.failures(id).unwrap();
    assert_eq!(
        failures
            .iter()
            .map(|f| (f.name.as_str(), f.output.as_deref()))
            .collect::<Vec<_>>(),
        [("a", Some("retried")), ("d", Some("panicked"))]
    );
}

/// Each further run of three thousand passing tests adds under 20 kB, so a
/// thousand runs stay under 20 MB and recording every run needs no deletion.
/// The first runs, which store names once, are excluded from the per-run
/// growth and bounded separately.
#[test]
fn each_full_run_adds_a_bounded_number_of_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.db");
    let store = Store::open_at(&path).unwrap();
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let names: Vec<(String, String)> = (0..3000)
        .map(|i| {
            (
                format!("synthetic-package-{}::bin/suite", i % 12),
                format!("module_{}::tests::case_number_{i}_keeps_its_result", i / 40),
            )
        })
        .collect();
    let mut record = |store: &Store| {
        let mut run = Run::unrecorded("demo", "check", &[]);
        let id = store.begin(&run).unwrap();
        run.tests = names
            .iter()
            .map(|(binary, name)| TestOutcome {
                binary: binary.clone(),
                name: name.clone(),
                status: TestStatus::Passed,
                // Mostly fast tests with a long tail, as real suites have.
                duration: Duration::from_millis(match random() % 100 {
                    0 => 1000 + random() % 30_000,
                    1..10 => 100 + random() % 900,
                    _ => random() % 100,
                }),
                output: None,
            })
            .collect();
        store.finish(id, &run, Duration::from_secs(60)).unwrap();
    };
    // Move the write-ahead log into the database so its file holds every run.
    let size = |store: &Store| {
        store
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        std::fs::metadata(&path).unwrap().len()
    };
    for _ in 0..5 {
        record(&store);
    }
    let warm = size(&store);
    assert!(warm < 2_000_000, "first runs take {warm} bytes");
    const RUNS: u64 = 50;
    for _ in 0..RUNS {
        record(&store);
    }
    let per_run = (size(&store) - warm) / RUNS;
    assert!(per_run < 20_000, "{per_run} bytes per run");
}

#[test]
fn a_report_reads_one_snapshot_while_a_run_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.db");
    let writer = Store::open_at(&path).unwrap();
    let reader = Store::open_at(&path).unwrap();
    let mut run = Run::unrecorded("demo", "check", &[]);
    run.tree = Tree {
        head: Some("abc".into()),
        dirty: None,
        git_tree: Some("synthetic-tree".into()),
        observation_error: None,
    };
    let id = writer.begin(&run).unwrap();
    reader
        .read(|store| -> rusqlite::Result<()> {
            let started = store.run(id)?.unwrap();
            assert_eq!(started.status, "running");
            // The writer finishes the run while the report is half read: the
            // checkout changed under it and a test failed.
            run.tree.observation_error = Some("checkout changed during the run".into());
            run.tests.push(TestOutcome {
                binary: "demo".into(),
                name: "fails".into(),
                status: TestStatus::Failed,
                duration: Duration::from_millis(7),
                output: Some("panicked".into()),
            });
            writer.finish(id, &run, Duration::from_millis(9)).unwrap();
            assert!(store.failures(id)?.is_empty());
            assert!(store.run(id)?.unwrap().observation_error.is_none());
            Ok(())
        })
        .unwrap()
        .unwrap();
    let finished = reader.run(id).unwrap().unwrap();
    assert!(finished.observation_error.is_some());
    assert_eq!(reader.failures(id).unwrap().len(), 1);
}

/// Not a case of its own: the process that the next test ends by a signal.
#[test]
#[ignore = "started by a_signal_that_ends_a_run_is_recorded_with_its_stage"]
fn run_until_signalled() {
    let mut run = Run::start("demo", "check", &[]);
    let ready = std::env::var_os("SIGNAL_READY").unwrap();
    let nested = std::env::var_os("SIGNAL_DURING_CHILD").is_some();
    let result = run.validate(|run| {
        run.step("clippy", |run| {
            if nested {
                let script = "touch \"$SIGNAL_READY\"; sleep 60 & wait; exit 3";
                run.cargo_like(Command::new("sh").args(["-c", script]))
            } else {
                std::fs::write(&ready, "").map_err(|e| e.to_string())?;
                std::thread::sleep(Duration::from_secs(60));
                Ok(())
            }
        })
    });
    if result.is_ok() {
        std::fs::write("unexpected-build", "started").unwrap();
    }
    run.fail_with(&result);
    run.finish();
}

#[test]
fn a_signal_that_ends_a_run_is_recorded_with_its_stage() {
    for during_child in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "history::tests::run_until_signalled",
                "--ignored",
                "--test-threads=1",
            ])
            .env("XDG_STATE_HOME", dir.path())
            .env("SIGNAL_READY", &ready)
            .current_dir(dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if during_child {
            command.env("SIGNAL_DURING_CHILD", "1");
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "the run never began");
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the child is ours and not yet reaped.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let status = child.wait().unwrap();
        assert!(!dir.path().join("unexpected-build").exists());
        if !during_child {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(status.signal(), Some(libc::SIGTERM));
        }
        let store = Store::open_at(&dir.path().join("devkit/runs.db")).unwrap();
        let row = store.run(1).unwrap().unwrap();
        assert_eq!(row.status, "interrupted", "{:?}", row.failure);
        assert_eq!(
            row.failure.as_deref(),
            Some("ended by SIGTERM during clippy")
        );
    }
}

/// A repository whose default branch has one commit per entry of `versions`
/// and whose checkout then changes the file; the tree of each commit.
fn repository(root: &Path, versions: &[&str]) -> Vec<String> {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    let mut trees = Vec::new();
    for version in versions {
        std::fs::write(root.join("file"), version).unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", version]);
        trees.push(git(&["rev-parse", "HEAD^{tree}"]));
    }
    git(&["update-ref", "refs/remotes/origin/master", "HEAD"]);
    std::fs::write(root.join("file"), "the change").unwrap();
    git(&["commit", "-qam", "the change"]);
    trees
}

#[test]
fn failures_the_base_already_had_are_told_from_new_ones() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(&dir.path().join("runs.db")).unwrap();
    let root = dir.path().join("checkout");
    std::fs::create_dir(&root).unwrap();
    let trees = repository(&root, &["first", "second", "third"]);
    let recorded = |tree: Tree, tests: &[(&str, &str, &str, u64)]| {
        let mut run = Run::unrecorded("demo", "test", &[]);
        run.tree = tree;
        let id = store.begin(&run).unwrap();
        run.failure = Some("test: failed".into());
        store.finish(id, &run, Duration::from_millis(1)).unwrap();
        record_tests(&store, id, tests);
        id
    };
    // A merge check knows the tree, not the commit it became.
    let at = |tree: &str, dirty: Option<&str>| Tree {
        head: Some("a commit this repository does not have".into()),
        dirty: dirty.map(str::to_owned),
        git_tree: Some(tree.to_owned()),
        observation_error: None,
    };
    let oldest = recorded(
        at(&trees[0], None),
        &[
            ("demo", "old", "failed", 1),
            ("demo", "repaired", "failed", 1),
            ("demo", "filtered_since", "failed", 1),
        ],
    );
    let newer = recorded(
        at(&trees[1], None),
        &[
            ("demo", "old", "failed", 1),
            ("demo", "repaired", "passed", 1),
            ("demo", "filtered_since", "filtered", 0),
        ],
    );
    recorded(
        at(&trees[2], Some("local edits")),
        &[("demo", "only_with_edits", "failed", 1)],
    );
    let run = recorded(
        Tree::observe(&root),
        &[
            ("demo", "old", "failed", 1),
            ("demo", "repaired", "failed", 1),
            ("demo", "filtered_since", "failed", 1),
            ("demo", "only_with_edits", "failed", 1),
            ("demo", "new", "failed", 1),
        ],
    );

    let known: Vec<(String, i64, usize)> = store
        .failed_on_base(run, &root)
        .unwrap()
        .into_iter()
        .map(|((_, name), base)| (name, base.run, base.behind))
        .collect();
    assert_eq!(
        known,
        [
            ("filtered_since".to_owned(), oldest, 2),
            ("old".to_owned(), newer, 1),
        ]
    );
}

#[test]
fn a_run_without_a_default_branch_has_no_base_failures() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(&dir.path().join("runs.db")).unwrap();
    let id = store.begin(&Run::unrecorded("demo", "test", &[])).unwrap();
    record_tests(&store, id, &[("demo", "fails", "failed", 1)]);
    assert!(store.failed_on_base(id, dir.path()).unwrap().is_empty());
}
