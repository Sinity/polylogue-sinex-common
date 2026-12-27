//! `xtask why`: what a recorded run's outcome means and the command to run
//! next. The verdict comes from what the run recorded. Where that does not
//! settle the cause it says what is missing instead of guessing.
use super::{quote, run_json, run_line};
use crate::history::{DiagnosticRow, FailedTest, Level, RunRow, Store};
use serde_json::{Value, json};
use std::path::Path;

/// What kind of thing decided a run's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Passed,
    Running,
    /// A signal the run could observe ended it.
    Cancelled,
    /// The process disappeared without recording anything.
    Interrupted,
    Stalled,
    Test,
    Build,
    Lint,
    /// The arguments selected nothing or were refused.
    Selection,
    /// A service, tool or fixture the run needs did not start.
    Environment,
    /// The machine stopped a step: a kill, or no memory, space or handles.
    Infrastructure,
    /// The checkout changed while it was being checked.
    SourceChanged,
    /// One of the product's own checks refused.
    Check,
    /// The run failed without recording what decided it.
    MissingEvidence,
}

impl Kind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Running => "running",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Stalled => "stalled",
            Self::Test => "test",
            Self::Build => "build",
            Self::Lint => "lint",
            Self::Selection => "selection",
            Self::Environment => "environment",
            Self::Infrastructure => "infrastructure",
            Self::SourceChanged => "source-changed",
            Self::Check => "check",
            Self::MissingEvidence => "missing-evidence",
        }
    }
}

/// What a run recorded, as far as its diagnosis needs it.
pub(super) struct Evidence<'a> {
    pub status: &'a str,
    pub failure: &'a str,
    /// The first stage that failed, or the one a run without stages began.
    pub stage: Option<&'a str>,
    pub failed_tests: usize,
    pub errors: &'a [DiagnosticRow],
}

/// How Cargo refuses arguments, before it compiles anything.
const ARGUMENT_ERRORS: &[&str] = &[
    "did not match any packages",
    "none of the selected packages contains",
    "does not contain this feature",
    "error: unexpected argument",
    "error: unrecognized subcommand",
    "error: no such command",
];

/// The exit status a step's failure names, such as 101.
fn exit_status(failure: &str) -> Option<i32> {
    let (_, rest) = failure.split_once("exited with exit status: ")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    rest[..digits].parse().ok()
}

/// Messages of the kernel, the linker and the allocator, not of the code.
fn exhausted(text: &str) -> Option<&'static str> {
    [
        ("No space left on device", "a disk or tmpfs is full"),
        ("Disk quota exceeded", "a disk quota is exhausted"),
        ("Cannot allocate memory", "memory could not be allocated"),
        ("Too many open files", "the open file limit was reached"),
        (
            "Resource temporarily unavailable",
            "a process or memory limit was reached",
        ),
        ("(signal: 9, SIGKILL: kill)", "a build process was killed"),
        (
            "(signal: 7, SIGBUS",
            "a mapped file could not be read, often because its disk is full",
        ),
    ]
    .into_iter()
    .find(|(needle, _)| text.contains(needle))
    .map(|(_, meaning)| meaning)
}

/// The kind and cause of a run's outcome.
pub(super) fn classify(evidence: &Evidence<'_>) -> (Kind, String) {
    let Evidence {
        status,
        failure,
        stage,
        failed_tests,
        errors,
    } = evidence;
    let at = stage.map_or(String::new(), |stage| format!(" during {stage}"));
    match *status {
        "passed" => return (Kind::Passed, "Every step passed.".into()),
        "running" => return (Kind::Running, format!("Still running{at}.")),
        "stalled" => return (Kind::Stalled, failure.to_string()),
        "interrupted" if failure.starts_with("ended by ") => {
            return (
                Kind::Cancelled,
                format!("The run was {failure}. That is no verdict on the code."),
            );
        }
        "interrupted" => {
            return (
                Kind::Interrupted,
                format!(
                    "The run's process ended{at} without recording a result: it was killed or the machine restarted. That is no verdict on the code."
                ),
            );
        }
        _ => {}
    }
    if failure.contains("exited with signal: ") {
        return (
            Kind::Infrastructure,
            format!("A step was killed{at}: {failure}"),
        );
    }
    let exhausted = exhausted(failure).or_else(|| {
        errors
            .iter()
            .find_map(|diagnostic| exhausted(&diagnostic.text))
    });
    if let Some(meaning) = exhausted {
        return (
            Kind::Infrastructure,
            format!("The machine stopped the run{at}: {meaning}."),
        );
    }
    if *failed_tests > 0 {
        return (Kind::Test, format!("{failed_tests} tests failed."));
    }
    let stage = stage.unwrap_or_default();
    if !errors.is_empty() {
        let kind = if stage.starts_with("clippy") || stage.ends_with("clippy") {
            Kind::Lint
        } else {
            Kind::Build
        };
        return (kind, format!("{} compiler errors{at}.", errors.len()));
    }
    // An older run records this without a failed stage.
    if failure.starts_with("checkout changed") || failure.starts_with("the checkout changed") {
        return (
            Kind::SourceChanged,
            "The checkout changed while it was being checked, so the result describes neither version.".into(),
        );
    }
    let nextest = failure.contains("nextest run`");
    match exit_status(failure) {
        Some(4) if nextest => {
            return (
                Kind::Selection,
                "No test matched the arguments, so none ran.".into(),
            );
        }
        // 94 refuses a filterset, 96 the other arguments.
        Some(94 | 96) if nextest => {
            return (
                Kind::Selection,
                format!("Nextest refused the arguments: {failure}"),
            );
        }
        Some(100) if nextest => {
            return (
                Kind::MissingEvidence,
                "Nextest reported failed tests, but no failed test was recorded.".into(),
            );
        }
        _ => {}
    }
    if ["selection", "affected targets", "affected comparison"]
        .iter()
        .any(|name| stage.ends_with(name))
        || failure.contains("--failed: ")
        || ARGUMENT_ERRORS.iter().any(|text| failure.contains(text))
    {
        return (Kind::Selection, failure.to_string());
    }
    if stage == "fmt" || stage == "ignored errors" {
        return (Kind::Lint, failure.to_string());
    }
    // A template build that fails to compile is the code's failure.
    if failure.contains("could not compile") || failure.contains("error[E") {
        return (Kind::Build, failure.to_string());
    }
    if matches!(stage, "database" | "nats") || stage.ends_with(" setup") {
        return (Kind::Environment, failure.to_string());
    }
    if stage.ends_with(" report") {
        return (
            Kind::MissingEvidence,
            format!("The tests ran, but their report could not be used: {failure}"),
        );
    }
    let cargo = [
        "`cargo check`",
        "`cargo clippy`",
        "`cargo build`",
        "`cargo test`",
    ];
    if nextest || cargo.iter().any(|command| failure.contains(command)) {
        return if failure.contains(": error") {
            (Kind::Build, failure.to_string())
        } else {
            (
                Kind::MissingEvidence,
                format!(
                    "Cargo failed{at} and recorded no compiler error. Its own message is only in the run's output: {failure}"
                ),
            )
        };
    }
    if failure.is_empty() {
        return (
            Kind::MissingEvidence,
            "The run failed without recording why.".into(),
        );
    }
    (Kind::Check, failure.to_string())
}

/// The part of a failed test's output that says what went wrong: from the
/// panic or error on, else the end; and whether that leaves anything out.
pub(super) fn excerpt(output: &str) -> (Vec<&str>, bool) {
    const LINES: usize = 12;
    let lines: Vec<&str> = output.trim_end().lines().collect();
    // Nextest's summary repeats the panic's first line ahead of the captured
    // output; the message itself follows only the captured one.
    let panics = |line: &str| line.contains("panicked at ");
    let start = lines
        .windows(2)
        .position(|pair| panics(pair[0]) && !pair[1].trim().is_empty())
        .or_else(|| lines.iter().position(|line| panics(line)))
        .or_else(|| {
            lines
                .iter()
                .position(|line| line.trim_start().starts_with("Error: "))
        })
        .unwrap_or(lines.len().saturating_sub(LINES));
    let shown: Vec<&str> = lines[start..]
        .iter()
        .take_while(|line| {
            !line.starts_with("note: run with `RUST_BACKTRACE")
                && !line.starts_with("stack backtrace:")
        })
        .take(LINES)
        .copied()
        .collect();
    let cut = shown.len() < lines.len();
    (shown, cut)
}

struct Next {
    command: String,
    purpose: &'static str,
}

fn arguments(run: &RunRow) -> Vec<String> {
    serde_json::from_str(&run.args).unwrap_or_default()
}

/// The arguments of a test run, before `--`, without options `drop` names.
/// An option with a separate value loses that too when `drop` says so.
fn without(args: &[String], drop: &[(&str, bool)]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            kept.push(arg.clone());
            kept.extend(args.cloned());
            break;
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), false), |(flag, _)| (flag, true));
        match drop.iter().find(|(name, _)| *name == flag) {
            Some((_, true)) if !inline => {
                args.next();
            }
            Some(_) => {}
            None => kept.push(arg.clone()),
        }
    }
    kept
}

fn command(xtask: &str, verb: &str, args: &[String]) -> String {
    std::iter::once(xtask.to_owned())
        .chain(std::iter::once(verb.to_owned()))
        .chain(args.iter().map(|arg| quote(arg)))
        .collect::<Vec<_>>()
        .join(" ")
}

const TARGETS: &[(&str, bool)] = &[
    ("--lib", false),
    ("--bins", false),
    ("--tests", false),
    ("--examples", false),
    ("--bin", true),
    ("--test", true),
    ("--example", true),
];

/// The commands that move a diagnosed run forward, the first one first.
fn next(kind: Kind, run: &RunRow, stage: Option<&str>, errors: bool, xtask: &str) -> Vec<Next> {
    let args = arguments(run);
    let again = || Next {
        command: command(xtask, &run.command, &args),
        purpose: "run it again",
    };
    match kind {
        Kind::Passed | Kind::Running => vec![],
        Kind::Test => {
            // The failures were in a narrower selection at the time; the
            // changes since may no longer select them.
            let mut kept = if run.command == "test" {
                without(
                    &args,
                    &[
                        ("--changed", false),
                        ("--base", true),
                        ("--failed", true),
                        ("--partition", true),
                        ("--no-run", false),
                        // The failed tests passed these filters already.
                        ("-E", true),
                        ("--filterset", true),
                        ("--filter-expr", true),
                    ],
                )
            } else {
                vec![]
            };
            let end = kept
                .iter()
                .position(|arg| arg == "--")
                .unwrap_or(kept.len());
            kept.splice(end..end, ["--failed".to_owned(), run.id.to_string()]);
            vec![
                Next {
                    command: command(xtask, "test", &kept),
                    purpose: "run only the tests that failed",
                },
                Next {
                    command: format!("{xtask} history failures {} --full", run.id),
                    purpose: "read their whole output",
                },
            ]
        }
        Kind::Build | Kind::Lint => {
            let mut steps = vec![];
            if stage == Some("fmt") {
                steps.push(Next {
                    command: "nix develop .#format -c cargo fmt --all".into(),
                    purpose: "format",
                });
            } else if errors {
                steps.push(Next {
                    command: format!("{xtask} history diagnostics {} --level error", run.id),
                    purpose: "read the compiler's messages",
                });
            }
            steps.push(again());
            steps
        }
        Kind::Selection => {
            let wider = without(&args, TARGETS);
            let mut steps = vec![];
            if run.command == "test" && wider != args {
                steps.push(Next {
                    command: command(xtask, "test", &wider),
                    purpose: "look in every target, not only the ones named",
                });
            }
            let failure = run.failure.as_deref().unwrap_or_default();
            steps.push(
                if ARGUMENT_ERRORS.iter().any(|text| failure.contains(text)) {
                    Next {
                        command: format!(
                            "{} tree --workspace --depth 0 --format '{{p}} {{f}}'",
                            xtask.trim_end_matches(" xtask")
                        ),
                        purpose: "list the packages and their features, to correct the arguments",
                    }
                } else {
                    Next {
                        command: format!("{xtask} changed --explain"),
                        purpose: "see what the current changes select",
                    }
                },
            );
            steps
        }
        Kind::Environment | Kind::Infrastructure => vec![
            Next {
                command: format!("{xtask} doctor"),
                purpose: "check the tools and space a run needs",
            },
            again(),
        ],
        Kind::Check if stage == Some("generated files") => vec![
            Next {
                command: format!("{xtask} gen"),
                purpose: "refresh generated files",
            },
            again(),
        ],
        Kind::Cancelled
        | Kind::Interrupted
        | Kind::Stalled
        | Kind::SourceChanged
        | Kind::Check
        | Kind::MissingEvidence => vec![again()],
    }
}

/// The names a filter asks for: the text in each `test(...)`.
fn wanted_names(args: &[String]) -> Vec<&str> {
    let mut names = Vec::new();
    for arg in args.iter().take_while(|arg| arg.as_str() != "--") {
        for part in arg.split("test(").skip(1) {
            let name = part.split(')').next().unwrap_or_default();
            let name = name.trim_start_matches(['=', '~']).trim();
            if !name.is_empty() && !name.starts_with('/') {
                names.push(name);
            }
        }
    }
    names
}

/// Details that only the store can add to an empty selection.
fn selection_details(store: &Store, args: &[String]) -> Result<Vec<String>, String> {
    let mut details = vec![format!(
        "arguments: {}",
        args.iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(" ")
    )];
    for name in wanted_names(args) {
        let known = store.names_like(name).map_err(|e| e.to_string())?;
        details.push(if known.is_empty() {
            format!("no recorded test name contains {name:?}")
        } else {
            format!("recorded test names with {name:?}: {}", known.join(", "))
        });
    }
    let targets: Vec<&str> = args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .filter(|arg| TARGETS.iter().any(|(flag, _)| flag == arg))
        .map(String::as_str)
        .collect();
    if !targets.is_empty() {
        details.push(format!(
            "{} leaves out every other target's tests",
            targets.join(" ")
        ));
    }
    Ok(details)
}

fn location(d: &DiagnosticRow) -> String {
    match (&d.file, d.line) {
        (Some(file), Some(line)) => format!("{file}:{line}"),
        (Some(file), None) => file.clone(),
        _ => d.package.clone(),
    }
}

/// How a run's plan compares with the tests it reports.
fn selection_outcome(store: &Store, id: i64) -> Result<Value, String> {
    let plans = store.selections(id).map_err(|e| e.to_string())?;
    if plans.is_empty() {
        return Ok(Value::Null);
    }
    let mut packages = std::collections::BTreeMap::<String, [i64; 3]>::new();
    for (binary, status, count) in store.binary_counts(id).map_err(|e| e.to_string())? {
        let package = binary.split("::").next().unwrap_or_default().to_owned();
        let counts = packages.entry(package).or_default();
        counts[match status {
            "ignored" => 2,
            "filtered" | "skipped" => 1,
            _ => 0,
        }] += count;
    }
    let ran_nothing: Vec<String> = plans
        .iter()
        .filter_map(|plan| plan["changes"]["packages"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|package| packages.get(*package).is_none_or(|counts| counts[0] == 0))
        .map(str::to_owned)
        .collect();
    Ok(json!({
        "steps": plans,
        "observed": packages.iter().map(|(package, [ran, filtered, ignored])|
            json!({"package": package, "ran": ran, "filtered": filtered, "ignored": ignored}))
            .collect::<Vec<_>>(),
        "planned_packages_that_ran_nothing": ran_nothing,
    }))
}

/// The whole diagnosis of a run, as text or one JSON object.
/// `chosen` is false when the caller named no run and got the newest one,
/// which in a shared checkout can be someone else's.
pub(super) fn why(
    store: &Store,
    run: &RunRow,
    root: &Path,
    chosen: bool,
    json: bool,
) -> Result<String, String> {
    let read = |e: rusqlite::Error| e.to_string();
    let stages = store.stages(run.id).map_err(read)?;
    let announced = store.last_stage(run.id).map_err(read)?;
    let stage = stages
        .iter()
        .find(|(_, _, ok)| !ok)
        .map(|(name, ..)| name.as_str())
        .or_else(|| {
            matches!(run.status.as_str(), "running" | "interrupted")
                .then_some(announced.as_ref().map(|(name, _)| name.as_str()))
                .flatten()
        });
    let failures: Vec<FailedTest> = store.failures(run.id).map_err(read)?;
    let (failed, flaky): (Vec<_>, Vec<_>) = failures
        .into_iter()
        .partition(|test| test.status == "failed");
    let errors = store.diagnostics(run.id, Level::Error).map_err(read)?;
    let job = store.job_of(run.id).map_err(read)?;
    let (kind, cause) = classify(&Evidence {
        status: &run.status,
        failure: run.failure.as_deref().unwrap_or_default(),
        stage,
        failed_tests: failed.len(),
        errors: &errors,
    });

    let mut details = Vec::new();
    let mut missing = Vec::new();
    if kind == Kind::Selection {
        details = selection_details(store, &arguments(run))?;
    }
    if kind == Kind::Interrupted && announced.is_none() {
        missing.push(
            "which stage it reached: it ended before its first, or an older devkit recorded it"
                .to_owned(),
        );
    }
    if matches!(
        kind,
        Kind::Interrupted | Kind::Cancelled | Kind::Infrastructure | Kind::MissingEvidence
    ) {
        missing.push(match &job {
            Some(job) => {
                format!(
                    "what ended it: ask the job runner about job {job}, which also has its output"
                )
            }
            None => {
                "what ended it: it ran outside a job runner, so only its terminal had its output"
                    .to_owned()
            }
        });
    }
    if let Some(error) = &run.observation_error {
        missing.push(format!("the source it checked: {error}"));
    }
    let now = crate::Tree::observe(root);
    let same_source = store.checked(run.id, &now).map_err(read)?;
    if !same_source && kind != Kind::Passed && kind != Kind::Running {
        details.push("this checkout is not known to hold the source that run checked".to_owned());
    }
    if let Some(job) = &job
        && !chosen
        && std::env::var("DEVKIT_JOB_ID").ok().as_ref() != Some(job)
    {
        details.push(format!(
            "no run was named, so this is the checkout's last, by job {job}; for another, give its run ID or --job JOB_ID"
        ));
    }
    let mut elsewhere = Vec::new();
    for test in &failed {
        elsewhere.push(
            store
                .failed_elsewhere(run, &test.binary, &test.name)
                .map_err(read)?,
        );
    }
    let base = store.failed_on_base(run.id, root).map_err(read)?;
    let known = |test: &FailedTest| base.get(&(test.binary.clone(), test.name.clone()));
    // What the change may have broken comes first.
    let mut failed: Vec<_> = failed.iter().zip(&elsewhere).collect();
    failed.sort_by_key(|(test, _)| known(test).is_some());
    let xtask = crate::cargo::xtask(root);
    let steps = next(kind, run, stage, !errors.is_empty(), xtask);
    let selection = selection_outcome(store, run.id)?;
    let builds = store.builds(run.id).map_err(read)?;

    if json {
        return Ok(json!({
            "run": run_json(run),
            "job_id": job,
            "kind": kind.as_str(),
            "stage": stage,
            "cause": cause,
            "details": details,
            "missing": missing,
            "next": steps.iter().map(|step| json!({"command": step.command, "purpose": step.purpose})).collect::<Vec<_>>(),
            "failed_tests": failed.iter().map(|(test, runs)| {
                let (lines, cut) = excerpt(test.output.as_deref().unwrap_or_default());
                json!({"binary": test.binary, "name": test.name, "duration_ms": test.duration_ms,
                    "excerpt": lines.join("\n"), "excerpt_is_partial": cut,
                    "also_failed_in_runs": runs,
                    "failed_on_base": known(test).map(|base| json!({"run": base.run,
                        "commit": base.commit, "commits_before_base": base.behind}))})
            }).collect::<Vec<_>>(),
            "flaky_tests": flaky.iter().map(|test| json!({"binary": test.binary, "name": test.name})).collect::<Vec<_>>(),
            "errors": errors.iter().map(|d| json!({"package": d.package, "code": d.code, "file": d.file, "line": d.line,
                "message": d.text.lines().next()})).collect::<Vec<_>>(),
            "stages": stages.iter().map(|(name, ms, ok)| json!({"name": name, "duration_ms": ms, "ok": ok})).collect::<Vec<_>>(),
            "builds": builds,
            "job": job,
            "selection": selection,
        })
        .to_string());
    }

    const SHOWN: usize = 10;
    let mut lines = vec![run_line(run)];
    if run.checkout != root.display().to_string() {
        lines.push(format!("  recorded in {}", run.checkout));
    }
    if let Some(job) = &job {
        lines.push(format!("  run by job {job}"));
    }
    lines.push(format!("{}: {cause}", kind.as_str()));
    if !base.is_empty() {
        lines.push(format!(
            "  {} of {} failed tests already failed without this change",
            base.len(),
            failed.len()
        ));
    }
    for (test, runs) in failed.iter().take(SHOWN) {
        lines.push(format!("  {} {}", test.binary, test.name));
        if let Some(base) = known(test) {
            lines.push(format!("    {base}"));
        }
        let (excerpt, _) = excerpt(test.output.as_deref().unwrap_or_default());
        lines.extend(excerpt.iter().map(|line| format!("    {line}")));
        if !runs.is_empty() {
            let runs: Vec<String> = runs.iter().map(i64::to_string).collect();
            lines.push(format!(
                "    also failed at other commits: runs {}",
                runs.join(", ")
            ));
        }
    }
    if failed.len() > SHOWN {
        lines.push(format!("  and {} more failed tests", failed.len() - SHOWN));
    }
    if failed.is_empty() {
        for d in errors.iter().take(SHOWN) {
            lines.push(format!(
                "  {}: {}",
                location(d),
                d.text.lines().next().unwrap_or_default()
            ));
        }
        if errors.len() > SHOWN {
            lines.push(format!("  and {} more errors", errors.len() - SHOWN));
        }
    }
    for test in &flaky {
        lines.push(format!("  flaky: {} {}", test.binary, test.name));
    }
    lines.extend(details.iter().map(|detail| format!("  {detail}")));
    lines.extend(missing.iter().map(|gap| format!("  not recorded: {gap}")));
    if let Some(idle) = selection["planned_packages_that_ran_nothing"]
        .as_array()
        .filter(|idle| !idle.is_empty())
    {
        let idle: Vec<&str> = idle.iter().filter_map(Value::as_str).collect();
        lines.push(format!("  selected but ran no test: {}", idle.join(", ")));
    }
    if !stages.is_empty() {
        let stages: Vec<String> = stages
            .iter()
            .filter(|(_, ms, ok)| *ms >= 100 || !ok)
            .map(|(name, ms, _)| format!("{name} {:.1}s", *ms as f64 / 1000.0))
            .collect();
        lines.push(format!("  stages: {}", stages.join(", ")));
    }
    if !steps.is_empty() {
        lines.push("next:".into());
        for step in &steps {
            lines.push(format!("  {}  # {}", step.command, step.purpose));
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests;
