use super::super::tests::record_tests;
use super::*;
use crate::select::Workspace;
use std::path::Path;

fn store() -> Store {
    Store::open_at(Path::new(":memory:")).unwrap()
}

fn now() -> i64 {
    super::super::millis(std::time::SystemTime::now())
}

/// A finished run on this host and toolchain at one source.
fn run(store: &Store, id: i64, args: &str, tree: &str, status: &str) {
    store
        .conn
        .execute(
            "INSERT INTO runs(id,project,checkout,command,args,pid,started_ms,duration_ms,status,git_tree,toolchain,host)
             VALUES(?1,'demo','/w'||?1,'test',?2,0,?3,1000,?4,?5,?6,?7)",
            params![id, args, now() - 1000 + id, status, tree, super::super::toolchain(), super::super::host()],
        )
        .unwrap();
}

fn plan(store: &Store, run: i64, changes: Value) {
    let plan = json!({"stage": "test", "arguments": [], "changes": changes, "rerun_reports": false,
        "failed_run": null, "linked_common": false,
        "environment": crate::run::environment_digest(std::env::vars_os())});
    store
        .conn
        .execute(
            "INSERT INTO selections VALUES (?1, 0, ?2)",
            params![run, plan.to_string()],
        )
        .unwrap();
}

fn at(tree: &str) -> Tree {
    Tree {
        head: Some("commit".into()),
        dirty: None,
        git_tree: Some(tree.into()),
        observation_error: None,
    }
}

#[test]
fn only_an_identical_recorded_scope_is_reusable() {
    let args = vec!["-p".to_owned(), "store".to_owned()];
    let same = r#"["-p","store"]"#;
    let answer = |store: &Store, tree: &Tree, args: &[String], linked| {
        store.reuse("demo", args, tree, linked).unwrap()
    };
    let s = store();
    run(&s, 1, same, "tree", "passed");
    // An older devkit left no scope: a merge check may have narrowed it.
    let refused = answer(&s, &at("tree"), &args, false);
    assert_eq!(refused["reusable"], false);
    assert_eq!(
        refused["near_misses"][0]["differs"],
        json!(["scope not recorded"])
    );
    run(&s, 2, same, "tree", "passed");
    plan(&s, 2, Value::Null);
    let accepted = answer(&s, &at("tree"), &args, false);
    assert_eq!(accepted["reusable"], true, "{accepted}");
    assert_eq!(accepted["passed_runs"], json!([2]));

    let mut dirty = at("tree");
    dirty.dirty = Some("changes".into());
    assert_eq!(answer(&s, &dirty, &args, false)["reusable"], false);
    assert_eq!(answer(&s, &at("other"), &args, false)["reusable"], false);
    assert_eq!(answer(&s, &at("tree"), &[], false)["reusable"], false);
    assert_eq!(answer(&s, &at("tree"), &args, true)["reusable"], false);
    let moving = ["--changed".to_owned()];
    assert_eq!(answer(&s, &at("tree"), &moving, false)["reusable"], false);

    assert!(s.checked(2, &at("tree")).unwrap());
    assert!(!s.checked(2, &dirty).unwrap());
    assert!(!s.checked(2, &at("other")).unwrap());

    // One failure of the same scope outweighs any number of passes.
    run(&s, 3, same, "tree", "failed");
    plan(&s, 3, Value::Null);
    let conflicting = answer(&s, &at("tree"), &args, false);
    assert_eq!(conflicting["reusable"], false);
    assert_eq!(conflicting["failed_runs"], json!([3]));

    let s = store();
    run(&s, 1, same, "tree", "passed");
    plan(&s, 1, json!({"base": "x"}));
    let narrowed = answer(&s, &at("tree"), &args, false);
    assert_eq!(
        narrowed["near_misses"][0]["differs"],
        json!(["ran a narrowed selection"])
    );
}

#[test]
fn unrun_tests_and_failures_a_narrowed_run_missed_are_named() {
    let s = store();
    run(&s, 1, "[]", "tree", "passed");
    plan(&s, 1, json!({"base": "x"}));
    record_tests(
        &s,
        1,
        &[
            ("store", "runs", "passed", 5),
            ("store", "left_out", "filtered", 0),
            ("store", "never", "filtered", 0),
            ("store", "slow", "ignored", 0),
        ],
    );
    run(&s, 2, "[]", "tree", "failed");
    record_tests(
        &s,
        2,
        &[
            ("store", "runs", "passed", 5),
            // One pass of a repeated run is the same test.
            ("store@stress-0", "runs", "passed", 5),
            ("store", "left_out", "failed", 9),
            ("store", "never", "filtered", 0),
            ("store", "slow", "ignored", 0),
        ],
    );
    let answer = s.unrun("demo", &["/w1".into(), "/w2".into()], 14).unwrap();
    assert_eq!(answer["tests"], 4);
    assert_eq!(
        answer["not_run"],
        json!([{"binary": "store", "name": "never"}])
    );
    assert_eq!(
        answer["ignored"],
        json!([{"binary": "store", "name": "slow"}])
    );
    assert_eq!(
        answer["missed_by_selection"],
        json!([{"binary": "store", "name": "left_out", "narrowed_run": 1, "failed_run": 2}])
    );
}

#[test]
fn messages_are_gone_only_after_a_build_that_finished() {
    let s = store();
    for (id, status) in [(1, "failed"), (2, "failed"), (3, "passed")] {
        run(&s, id, "[]", "tree", status);
    }
    let warn = |run: i64, line: i64, text: &str| {
        let hash = format!("{text}{line}");
        s.conn
            .execute(
                "INSERT INTO diagnostic_texts VALUES (?1, ?2)",
                params![hash, format!("warning: {text}\n --> src/lib.rs:{line}")],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO diagnostics VALUES (?1,'store','warning',NULL,'src/lib.rs',?2,?3)",
                params![run, line, hash],
            )
            .unwrap();
    };
    warn(1, 4, "unused");
    warn(1, 5, "dead code");
    warn(2, 40, "unused");
    warn(3, 41, "unused");
    warn(3, 9, "shadowed");
    let stopped = s.diagnostic_changes("demo", 1, 2, Level::Warning).unwrap();
    assert_eq!(stopped["unchanged"], 1);
    assert!(stopped["gone"].is_null());
    assert_eq!(stopped["not_seen"][0]["message"], "warning: dead code");
    let finished = s.diagnostic_changes("demo", 1, 3, Level::Warning).unwrap();
    assert_eq!(finished["gone"][0]["message"], "warning: dead code");
    assert_eq!(finished["new"][0]["message"], "warning: shadowed");
    assert!(s.diagnostic_changes("other", 1, 3, Level::Warning).is_err());
    run(&s, 4, r#"["-p","x"]"#, "tree", "passed");
    assert!(s.diagnostic_changes("demo", 1, 4, Level::Warning).is_err());
}

fn git(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn an_estimate_counts_known_tests_and_names_comparable_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"user\"]\nresolver = \"2\"\n",
    );
    write(
        "core/Cargo.toml",
        "[package]\nname = \"core-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write("core/src/lib.rs", "");
    write(
        "user/Cargo.toml",
        "[package]\nname = \"user-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore-x = { path = \"../core\" }\n",
    );
    write("user/src/lib.rs", "");
    assert!(
        crate::cargo_command()
            .args(["generate-lockfile", "--offline"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    write("user/src/lib.rs", "pub fn changed() {}\n");
    let workspace = Workspace::read(root).unwrap();
    let changes = crate::select::Changes::capture(root, "HEAD", &Tree::observe(root)).unwrap();
    let plan = workspace.plan(&changes).unwrap();
    let members: BTreeSet<String> = workspace
        .members()
        .map(|(name, _)| name.to_owned())
        .collect();

    let s = store();
    let nothing = s.estimate("demo", &plan, &members).unwrap();
    assert!(nothing["test_build"]["median_ms"].is_null());
    assert_eq!(nothing["packages_without_history"], json!(["user-x"]));

    // Run 1 built exactly the planned package, run 2 the whole workspace.
    for (id, tests) in [
        (1, &[("user-x", "a", "passed", 30)][..]),
        (
            2,
            &[
                ("user-x", "a", "filtered", 0),
                ("user-x", "b", "passed", 12),
                ("core-x", "c", "passed", 500),
            ],
        ),
    ] {
        run(&s, id, "[]", "tree", "passed");
        s.conn
            .execute(
                "INSERT INTO stages VALUES (?1,0,'test build',?2,1),(?1,1,'test',?3,1)",
                params![id, id * 1000, id * 100],
            )
            .unwrap();
        record_tests(&s, id, tests);
    }
    let estimate = s.estimate("demo", &plan, &members).unwrap();
    assert_eq!(estimate["known_tests"], 2);
    assert_eq!(estimate["summed_test_ms"], json!({"tests": 2, "ms": 42}));
    assert_eq!(estimate["test_build"]["runs"], json!([1]));
    assert_eq!(estimate["test_build"]["median_ms"], 1000.0);
    assert_eq!(estimate["test"]["median_ms"], 100.0);
}

#[test]
fn unrelated_selections_cannot_hide_a_conflicting_failure() {
    let store = store();
    run(&store, 1, "[]", "tree", "failed");
    run(&store, 2, "[]", "tree", "passed");
    plan(&store, 1, Value::Null);
    plan(&store, 2, Value::Null);
    for id in 3..=51 {
        run(&store, id, &format!(r#"["case{id}"]"#), "tree", "passed");
        plan(&store, id, Value::Null);
    }
    let evidence = store.reuse("demo", &[], &at("tree"), false).unwrap();
    assert_eq!(evidence["reusable"], false);
    assert_eq!(evidence["failed_runs"], json!([1]));
    assert_eq!(evidence["passed_runs"], json!([2]));
    assert_eq!(evidence["near_misses"].as_array().unwrap().len(), 10);
}
