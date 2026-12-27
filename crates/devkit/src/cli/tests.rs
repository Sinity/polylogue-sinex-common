use super::*;
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[test]
fn history_queries_parse_test_names_and_checkouts() {
    let parsed = Cli::try_parse_from([
        "xtask",
        "history",
        "first-failing",
        "suite",
        "name",
        "--checkout",
        "/repo/a",
        "--checkout",
        "/repo/b",
        "--json",
    ])
    .unwrap();
    let Command::History(History::FirstFailing {
        binary,
        name,
        scope,
        json,
    }) = parsed.command
    else {
        panic!()
    };
    assert_eq!(
        (binary.as_str(), name.as_str(), json),
        ("suite", "name", true)
    );
    let store = Store::open_at(Path::new(":memory:")).unwrap();
    assert_eq!(
        scope.paths(&store, "demo", Path::new("/default")).unwrap(),
        vec!["/repo/a", "/repo/b"]
    );
    assert!(
        Cli::try_parse_from([
            "xtask",
            "history",
            "durations",
            "check",
            "--stage",
            "test build",
            "--args-json",
            "[]"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from(["xtask", "history", "diagnostic-groups", "--level", "info"]).is_err()
    );
    let scope = HistoryScope {
        checkouts: vec!["relative".into()],
        all_checkouts: false,
    };
    assert!(scope.paths(&store, "demo", Path::new("/default")).is_err());
}

#[test]
fn explicit_run_ids_keep_project_ownership_and_allow_named_cross_checkout_runs() {
    let store = Store::open_at(Path::new(":memory:")).unwrap();
    for (id, project, checkout) in [
        (1, "demo", "/repo"),
        (2, "other", "/private"),
        (3, "demo", "/another-checkout"),
    ] {
        store.connection().execute(
            "INSERT INTO runs(id,project,checkout,command,args,pid,started_ms,status) VALUES(?1,?2,?3,'test','[]',0,0,'passed')",
            rusqlite::params![id, project, checkout],
        ).unwrap();
    }
    assert_eq!(
        resolve(&store, "demo", Path::new("/repo"), None)
            .unwrap()
            .id,
        1
    );
    assert_eq!(
        resolve(&store, "demo", Path::new("/repo"), Some(3))
            .unwrap()
            .checkout,
        "/another-checkout"
    );
    let refused = resolve(&store, "demo", Path::new("/repo"), Some(2)).unwrap_err();
    assert_eq!(refused, "run is not in this project");
    assert!(!refused.contains("other"));
    assert!(!refused.contains("/private"));
    assert_eq!(
        resolve(&store, "demo", Path::new("/repo"), Some(999)).unwrap_err(),
        "no such run"
    );
    assert_eq!(
        resolve(&store, "demo", Path::new("/empty"), None).unwrap_err(),
        "no recorded runs for /empty"
    );
}

#[derive(Parser, Debug, PartialEq)]
struct PassThrough {
    #[arg(short)]
    p: Vec<String>,
    #[arg(short = 'E')]
    expression: Option<String>,
}

#[test]
fn pass_through_separates_attached_short_values_and_keeps_the_tail() {
    let args = |words: &[&str]| words.iter().map(|word| word.to_string()).collect();
    let (parsed, after) = parse_with_pass_through::<PassThrough>(
        args(&["xtask", "-pone", "-p=two", "-Etest(x)", "--", "-pthree"]),
        &["-p", "-E"],
    )
    .unwrap();
    assert_eq!(
        parsed,
        PassThrough {
            p: vec!["one".into(), "two".into()],
            expression: Some("test(x)".into()),
        }
    );
    assert_eq!(after, Some(vec!["--".to_owned(), "-pthree".to_owned()]));

    let (parsed, after) =
        parse_with_pass_through::<PassThrough>(args(&["xtask", "-p", "one"]), &["-p"]).unwrap();
    assert_eq!(parsed.p, ["one"]);
    assert_eq!(after, None);
}

#[test]
fn common_link_commands_parse_as_a_product_flattens_them() {
    #[derive(Parser)]
    enum Product {
        #[command(flatten)]
        Link(CommonLink),
    }
    assert!(matches!(
        Product::try_parse_from(["xtask", "link-common", "/checkout"]).unwrap(),
        Product::Link(CommonLink::LinkCommon { checkout: Some(path) }) if path == Path::new("/checkout")
    ));
    assert!(matches!(
        Product::try_parse_from(["xtask", "unlink-common"]).unwrap(),
        Product::Link(CommonLink::UnlinkCommon)
    ));
}

#[test]
fn extra_locks_join_only_when_present_or_left_backed_up() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let own = (
        root.join("Cargo.lock"),
        root.join(".cargo/common-link.lock"),
    );
    assert_eq!(
        common_link::locks(root, &["fuzz/Cargo.lock"]),
        std::slice::from_ref(&own)
    );

    std::fs::create_dir(root.join("fuzz")).unwrap();
    std::fs::write(root.join("fuzz/Cargo.lock"), "").unwrap();
    let fuzz = (
        root.join("fuzz/Cargo.lock"),
        root.join(".cargo/common-link.fuzz.lock"),
    );
    assert_eq!(
        common_link::locks(root, &["fuzz/Cargo.lock"]),
        [own.clone(), fuzz.clone()]
    );

    // A link interrupted after the lock was removed still restores it.
    std::fs::remove_file(&fuzz.0).unwrap();
    std::fs::create_dir(root.join(".cargo")).unwrap();
    std::fs::write(&fuzz.1, "").unwrap();
    assert_eq!(common_link::locks(root, &["fuzz/Cargo.lock"]), [own, fuzz]);
}

#[test]
fn failures_exit_nonzero_and_answer_json_on_stdout_under_json() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = report("no such run".into(), true, &mut out, &mut err);
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.is_empty());
    let answer: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(answer, json!({"error": {"message": "no such run"}}));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        report("no such run".into(), false, &mut out, &mut err),
        ExitCode::FAILURE
    );
    assert!(out.is_empty());
    assert_eq!(String::from_utf8(err).unwrap(), "no such run\n");
}

#[test]
fn status_without_runs_answers_json_and_diagnostic_levels_are_closed() {
    let store = Store::open_at(Path::new(":memory:")).unwrap();
    let answer: serde_json::Value =
        serde_json::from_str(&status(&store, "demo", Path::new("/repo"), true).unwrap()).unwrap();
    assert_eq!(answer, json!({"run": null}));
    assert_eq!(
        status(&store, "demo", Path::new("/repo"), false).unwrap(),
        "no recorded runs for /repo"
    );
    assert!(
        Cli::try_parse_from(["xtask", "history", "diagnostics", "--level", "warnings"]).is_err()
    );
    let Command::History(History::Diagnostics { level, .. }) =
        Cli::try_parse_from(["xtask", "history", "diagnostics", "--level", "error"])
            .unwrap()
            .command
    else {
        panic!()
    };
    assert_eq!(level, Level::Error);
}

#[test]
fn reproduce_takes_the_job_reference_from_the_queue_comment() {
    let help = Cli::try_parse_from(["xtask", "reproduce", "--help"])
        .err()
        .expect("requested help");
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    assert!(help.to_string().contains("reproduce <JOB>"));
    let reference = "42/sample-gate_check-12345678";
    let cli = Cli::try_parse_from(["xtask", "reproduce", reference]).unwrap();
    let Command::Reproduce { job } = cli.command else {
        panic!()
    };
    assert_eq!(job.to_string(), reference);
    for invalid in ["42", "42/", "42/other/extra", "42/bad id"] {
        assert!(Cli::try_parse_from(["xtask", "reproduce", invalid]).is_err());
    }
}

#[test]
fn printed_commands_read_back_as_the_same_arguments() {
    for argument in [
        "-p",
        "test(=a) | test(b)",
        "",
        "it's",
        "--base=origin/master",
        "$HOME `x`",
    ] {
        let output = Process::new("sh")
            .args(["-c", &format!("printf %s {}", quote(argument))])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), argument);
    }
}
