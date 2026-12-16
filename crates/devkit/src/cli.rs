//! Commands every project's xtask includes: `status`, `history …`,
//! `changed` and `land`. A project flattens [`Command`] into its own clap enum and
//! passes it to [`execute`]. `link-common` and `unlink-common` are
//! [`CommonLink`], flattened the same way and run by [`common_link`].
use crate::{
    history::{Level, RunRow, Store},
    select,
};
use serde_json::json;
use std::{
    env,
    io::Write,
    path::{Path, PathBuf},
    process::{Command as Process, ExitCode},
};

mod common_link;
#[cfg(feature = "pg")]
pub mod db;
pub mod tools;

pub use common_link::{COMMON_PATCH_FILE, CommonLink, common_link};

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Failing tests and compiler errors from this checkout's last run.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Read the recorded runs.
    #[command(subcommand)]
    History(History),
    /// The nextest filterset for packages changed since the merge base.
    Changed {
        #[arg(long, default_value = "origin/master")]
        base: String,
    },
    /// Recheck a local gate job at its original commit without merging.
    Reproduce {
        /// TASK_NUMBER/JOB_ID from the landing queue comment.
        job: crate::land::Job,
    },
    /// Check and land a pull request, verify it without merging, or run the queue.
    Land {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum History {
    /// Compare two passed runs with identical command scope, host and toolchain.
    Compare {
        before: i64,
        after: i64,
        #[arg(long)]
        json: bool,
    },
    /// Stages, slow tests and overlapping recorded runs of this project.
    /// Unknown resources stay unknown.
    Explain {
        run: i64,
        /// Also name the overlapping runs of other projects on this host,
        /// which are otherwise only counted.
        #[arg(long)]
        other_projects: bool,
        #[arg(long)]
        json: bool,
    },
    /// UTC daily totals, grouped by exact command scope, host and toolchain.
    CompareDays {
        before: String,
        after: String,
        #[arg(long)]
        json: bool,
    },
    /// Recent runs of this checkout, newest first.
    Runs {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Failed and flaky tests of a run, with their output (default: this
    /// checkout's last run).
    Failures {
        run: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    /// Compiler diagnostics of a run (default: this checkout's last run).
    Diagnostics {
        run: Option<i64>,
        /// `error`, or `warning` for warnings and errors.
        #[arg(long, value_enum, default_value_t = Level::Warning)]
        level: Level,
        #[arg(long)]
        json: bool,
    },
    /// Tests that passed in one run and failed in another at the same Git tree.
    Intermittent {
        #[command(flatten)]
        scope: HistoryScope,
        #[arg(long)]
        json: bool,
    },
    /// Every recorded result of one test, and the first failure.
    FirstFailing {
        binary: String,
        name: String,
        #[command(flatten)]
        scope: HistoryScope,
        #[arg(long)]
        json: bool,
    },
    /// Durations of passed runs of a command with exact arguments.
    Durations {
        command: String,
        /// The exact argument list as a JSON array; default: no arguments.
        #[arg(long, default_value = "[]")]
        args_json: String,
        /// One stage instead of the whole run.
        #[arg(long)]
        stage: Option<String>,
        #[command(flatten)]
        scope: HistoryScope,
        #[arg(long)]
        json: bool,
    },
    /// Equal compiler messages across this project's checkouts.
    DiagnosticGroups {
        #[arg(long, value_enum, default_value_t = Level::Warning)]
        level: Level,
        #[command(flatten)]
        scope: HistoryScope,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    /// Whether the command answers in JSON, failures included.
    fn json(&self) -> bool {
        match self {
            Command::Status { json } => *json,
            Command::History(history) => match history {
                History::Compare { json, .. }
                | History::Explain { json, .. }
                | History::CompareDays { json, .. }
                | History::Runs { json, .. }
                | History::Failures { json, .. }
                | History::Diagnostics { json, .. }
                | History::Intermittent { json, .. }
                | History::FirstFailing { json, .. }
                | History::Durations { json, .. }
                | History::DiagnosticGroups { json, .. } => *json,
            },
            Command::Changed { .. } | Command::Land { .. } | Command::Reproduce { .. } => false,
        }
    }
}

/// Which checkouts of the invoking project a query reads.
#[derive(Debug, clap::Args)]
pub struct HistoryScope {
    /// Absolute checkout path, repeatable; the checkout need not still exist.
    /// Default: this checkout.
    #[arg(long = "checkout")]
    checkouts: Vec<PathBuf>,
}

impl HistoryScope {
    fn paths(&self, root: &Path) -> Result<Vec<String>, String> {
        let mut selected = if self.checkouts.is_empty() {
            vec![root.to_path_buf()]
        } else {
            self.checkouts.clone()
        };
        if selected.iter().any(|path| !path.is_absolute()) {
            return Err("--checkout needs an absolute path".into());
        }
        selected.sort();
        selected.dedup();
        Ok(selected
            .iter()
            .map(|path| path.display().to_string())
            .collect())
    }
}

fn query_output(value: serde_json::Value, json: bool) -> Result<(), String> {
    let output = if json {
        serde_json::to_string(&value)
    } else {
        serde_json::to_string_pretty(&value)
    }
    .map_err(|error| error.to_string())?;
    println!("{output}");
    Ok(())
}

#[cfg(feature = "bench")]
#[derive(Debug, clap::Subcommand)]
pub enum Bench {
    /// Recent bench results of this project, newest first, one line each.
    Runs {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// One recorded result in full: its repetitions, their unit accounting
    /// and host load, and the comparison (default: the latest result).
    Show { result: Option<i64> },
}

/// Runs a [`Bench`] command; a project embeds [`Bench`] in its own `bench`
/// command next to its sample and run commands.
#[cfg(feature = "bench")]
pub fn bench(project: &str, command: Bench) -> ExitCode {
    let result = match command {
        Bench::Runs { limit } => with_store(|store| {
            for r in crate::bench::results(store, project, limit).map_err(|e| e.to_string())? {
                println!(
                    "{}",
                    json!({"id": r.id, "bench": r.bench, "sample": r.sample,
                           "storage": r.storage, "head": r.head, "recorded_ms": r.recorded_ms,
                           "headline": r.result.get("headline")})
                );
            }
            Ok(())
        }),
        Bench::Show { result } => with_store(|store| {
            let found = match result {
                Some(id) => crate::bench::result(store, project, id).map_err(|e| e.to_string())?,
                None => crate::bench::results(store, project, 1)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .next(),
            }
            .ok_or("no such bench result")?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "id": found.id, "bench": found.bench, "sample": found.sample,
                    "storage": found.storage, "head": found.head,
                    "recorded_ms": found.recorded_ms, "result": found.result,
                }))
                .unwrap_or_default()
            );
            Ok(())
        }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Parses the command line of an xtask command that hands arguments through
/// to test binaries. clap consumes the `--` that hands what follows to them,
/// so that part is split off and returned as written, `None` without a `--`.
/// With pass-through arguments allowed, clap reads a short option with an
/// attached value (`-pNAME`, `-p=NAME`) as the first argument it does not
/// interpret, so the short options `attached` are spelled as two words first.
pub fn parse_with_pass_through<C: clap::Parser>(
    mut args: Vec<String>,
    attached: &[&str],
) -> Result<(C, Option<Vec<String>>), clap::Error> {
    let after = args
        .iter()
        .position(|arg| arg == "--")
        .map(|separator| args.split_off(separator));
    let mut separated = Vec::with_capacity(args.len());
    for arg in args {
        match attached.iter().find_map(|flag| {
            Some((
                *flag,
                arg.strip_prefix(flag).filter(|value| !value.is_empty())?,
            ))
        }) {
            Some((flag, value)) => {
                separated.push(flag.to_owned());
                separated.push(value.strip_prefix('=').unwrap_or(value).to_owned());
            }
            None => separated.push(arg),
        }
    }
    Ok((C::try_parse_from(separated)?, after))
}

pub fn execute(project: &str, command: Command) -> ExitCode {
    let root = checkout_root();
    let json = command.json();
    let result = match command {
        Command::Reproduce { job } => std::env::set_current_dir(&root)
            .map_err(|e| e.to_string())
            .and_then(|()| crate::land::reproduce(project, &job)),
        Command::Land { arguments } => std::env::set_current_dir(&root)
            .map_err(|e| e.to_string())
            .and_then(|()| crate::land::run(&arguments)),
        Command::Changed { base } => {
            select::changed(&root, &base).map(|selection| match selection.filterset() {
                Some(filter) => println!("{filter}"),
                None => println!("all()"),
            })
        }
        Command::Status { json } => with_store(|store| {
            println!("{}", status(store, project, &root, json)?);
            Ok(())
        }),
        Command::History(History::Compare {
            before,
            after,
            json,
        }) => with_store(|store| query_output(store.compare(project, before, after)?, json)),
        Command::History(History::Explain {
            run,
            other_projects,
            json,
        }) => with_store(|store| query_output(store.explain(project, run, other_projects)?, json)),
        Command::History(History::CompareDays {
            before,
            after,
            json,
        }) => with_store(|store| {
            query_output(
                store.compare_days(project, &root.display().to_string(), &before, &after)?,
                json,
            )
        }),
        Command::History(History::Intermittent { scope, json }) => with_store(|store| {
            let paths = scope.paths(&root)?;
            query_output(
                store
                    .intermittent(project, &paths)
                    .map_err(|e| e.to_string())?,
                json,
            )
        }),
        Command::History(History::FirstFailing {
            binary,
            name,
            scope,
            json,
        }) => with_store(|store| {
            let paths = scope.paths(&root)?;
            query_output(
                store
                    .first_failing(project, &paths, &binary, &name)
                    .map_err(|e| e.to_string())?,
                json,
            )
        }),
        Command::History(History::Durations {
            command,
            args_json,
            stage,
            scope,
            json,
        }) => with_store(|store| {
            let paths = scope.paths(&root)?;
            let args: Vec<String> = serde_json::from_str(&args_json)
                .map_err(|e| format!("--args-json must be an array of strings: {e}"))?;
            query_output(
                store
                    .durations(project, &paths, &command, &args, stage.as_deref())
                    .map_err(|e| e.to_string())?,
                json,
            )
        }),
        Command::History(History::DiagnosticGroups { level, scope, json }) => with_store(|store| {
            let paths = scope.paths(&root)?;
            query_output(
                store
                    .diagnostic_groups(project, &paths, level)
                    .map_err(|e| e.to_string())?,
                json,
            )
        }),
        Command::History(History::Runs { limit, json }) => with_store(|store| {
            let runs = store
                .runs(project, &root.display().to_string(), limit)
                .map_err(|e| e.to_string())?;
            if json {
                println!("{}", json!(runs.iter().map(run_json).collect::<Vec<_>>()));
            } else {
                for run in &runs {
                    println!("{}", run_line(run));
                }
            }
            Ok(())
        }),
        Command::History(History::Failures { run, json }) => with_store(|store| {
            let run = resolve(store, project, &root, run)?;
            let failures = store.failures(run.id).map_err(|e| e.to_string())?;
            if json {
                let rows: Vec<_> = failures
                    .iter()
                    .map(|t| json!({"binary": t.binary, "name": t.name, "status": t.status, "duration_ms": t.duration_ms, "output": t.output}))
                    .collect();
                println!("{}", json!({"run": run_json(&run), "tests": rows}));
                return Ok(());
            }
            println!("{}", run_line(&run));
            if failures.is_empty() {
                println!("no failed or flaky tests recorded");
            }
            for test in &failures {
                println!(
                    "\n== {} {} {} ({} ms)",
                    test.status, test.binary, test.name, test.duration_ms
                );
                if let Some(output) = &test.output {
                    println!("{}", output.trim_end());
                }
            }
            Ok(())
        }),
        Command::History(History::Diagnostics { run, level, json }) => with_store(|store| {
            let run = resolve(store, project, &root, run)?;
            let rows = store
                .diagnostics(run.id, level)
                .map_err(|e| e.to_string())?;
            if json {
                let rows: Vec<_> = rows
                    .iter()
                    .map(|d| json!({"package": d.package, "level": d.level, "code": d.code, "file": d.file, "line": d.line, "text": d.text}))
                    .collect();
                println!("{}", json!({"run": run_json(&run), "diagnostics": rows}));
                return Ok(());
            }
            println!("{}", run_line(&run));
            if rows.is_empty() {
                println!("no diagnostics at {} level", level.as_str());
            }
            for d in &rows {
                println!("\n{}", d.text.trim_end());
            }
            Ok(())
        }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => report(error, json, &mut std::io::stdout(), &mut std::io::stderr()),
    }
}

/// A failed command exits nonzero. Under `--json` its error is the answer on
/// standard output, `{"error": {"message": ...}}`, and standard error stays
/// empty; otherwise the message goes to standard error.
fn report(error: String, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    // A broken output stream cannot report its own failure. Preserve the
    // failing exit code without writing JSON diagnostics to a second stream.
    if json {
        writeln!(out, "{}", json!({"error": {"message": error}}))
    } else {
        writeln!(err, "{error}")
    }
    .ok();
    ExitCode::FAILURE
}

/// The last run of this checkout, its failing tests and compiler errors.
/// A checkout without runs is an answer, not a failure: `{"run": null}`.
fn status(store: &Store, project: &str, root: &Path, json: bool) -> Result<String, String> {
    let checkout = root.display().to_string();
    let Some(run) = store
        .last_run(project, &checkout)
        .map_err(|e| e.to_string())?
    else {
        return Ok(if json {
            json!({"run": null}).to_string()
        } else {
            format!("no recorded runs for {checkout}")
        });
    };
    let counts = store.test_counts(run.id).map_err(|e| e.to_string())?;
    let failures = store.failures(run.id).map_err(|e| e.to_string())?;
    let errors = store
        .diagnostics(run.id, Level::Error)
        .map_err(|e| e.to_string())?;
    if json {
        return Ok(json!({
                "run": run_json(&run),
                "tests": counts.iter().map(|(s, n)| (s.clone(), json!(n))).collect::<serde_json::Map<_, _>>(),
                "failed_tests": failures.iter().map(|t| format!("{} {}", t.binary, t.name)).collect::<Vec<_>>(),
                "errors": errors.iter().map(|d| json!({"package": d.package, "file": d.file, "line": d.line, "code": d.code})).collect::<Vec<_>>(),
        })
        .to_string());
    }
    let mut lines = vec![run_line(&run)];
    if !counts.is_empty() {
        let parts: Vec<String> = counts.iter().map(|(s, n)| format!("{n} {s}")).collect();
        lines.push(format!("  tests: {}", parts.join(", ")));
    }
    for test in &failures {
        lines.push(format!("  {} {} {}", test.status, test.binary, test.name));
    }
    for d in &errors {
        let at = match (&d.file, d.line) {
            (Some(f), Some(l)) => format!("{f}:{l}"),
            (Some(f), None) => f.clone(),
            _ => String::new(),
        };
        let first = d.text.lines().next().unwrap_or_default();
        lines.push(format!("  error {} {at}: {first}", d.package));
    }
    if !failures.is_empty() {
        lines.push(format!("  output: xtask history failures {}", run.id));
    }
    if !errors.is_empty() {
        lines.push(format!(
            "  messages: xtask history diagnostics {} --level error",
            run.id
        ));
    }
    Ok(lines.join("\n"))
}

/// The named run, or this checkout's last; a missing run is a failure.
fn resolve(store: &Store, project: &str, root: &Path, run: Option<i64>) -> Result<RunRow, String> {
    let checkout = root.display().to_string();
    let row = match run {
        Some(id) => store.run(id),
        None => store.last_run(project, &checkout),
    }
    .map_err(|e| e.to_string())?;
    match row {
        Some(row) if row.project != project => Err("run is not in this project".into()),
        Some(row) => Ok(row),
        None if run.is_some() => Err("no such run".into()),
        None => Err(format!("no recorded runs for {checkout}")),
    }
}

fn run_line(run: &RunRow) -> String {
    let duration = run.duration_ms.map_or(String::new(), |ms| {
        format!(" in {:.1}s", ms as f64 / 1000.0)
    });
    let head = run.head.as_deref().map_or("no commit".into(), |h| {
        h.chars().take(10).collect::<String>()
    });
    let dirty = if run.observation_error.is_some() {
        "+unobserved"
    } else if run.dirty {
        "+changes"
    } else {
        ""
    };
    let mut line = format!(
        "run {}: {} {} at {head}{dirty}{duration}",
        run.id, run.command, run.status
    );
    if let Some(failure) = &run.failure {
        line += &format!(" ({failure})");
    }
    line
}

fn run_json(run: &RunRow) -> serde_json::Value {
    json!({
        "id": run.id, "project": run.project, "checkout": run.checkout, "command": run.command,
        "args": run.args, "head": run.head, "dirty": run.dirty,
        "git_tree": run.git_tree, "observation_error": run.observation_error, "started_ms": run.started_ms,
        "duration_ms": run.duration_ms, "status": run.status, "failure": run.failure,
    })
}

/// Opens the store and runs one command's queries in one read transaction,
/// so a report never mixes states before and after a concurrent write.
fn with_store(f: impl FnOnce(&Store) -> Result<(), String>) -> Result<(), String> {
    let store = Store::open().map_err(|e| format!("{}: {e}", Store::path().display()))?;
    store.read(f).map_err(|e| e.to_string())?
}

fn checkout_root() -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    Process::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or(cwd)
}

#[cfg(test)]
mod tests;
