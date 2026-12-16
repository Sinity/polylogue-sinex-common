//! `cargo xtask check` for this repository, plus devkit's shared commands.
use clap::Parser;
use devkit::cli::tools;
use std::path::Path;
const PROJECT: &str = "polylogue-sinex-common";

use devkit::{Nextest, Run};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "xtask")]
enum Cli {
    #[command(flatten)]
    Tools(tools::Tools),
    /// Type-check selected targets.
    Compile {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Build selected targets.
    Build {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Measure test coverage.
    Coverage(devkit::coverage::Coverage),
    /// Formatting, vocabulary and strict Clippy without running tests.
    Lint,
    /// Run a workspace binary or example.
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run Cargo benchmarks.
    Bench {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Formatting, clippy and every test.
    Check,
    /// Run selected tests, optionally limited to the current diff.
    Test {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    #[command(flatten)]
    Shared(devkit::cli::Command),
}

fn main() -> ExitCode {
    match Cli::parse() {
        Cli::Lint => tools::recorded(PROJECT, "lint", |run| Ok(lint(run)?)),
        Cli::Run { args } => tools::cargo(PROJECT, "run", &args),
        Cli::Bench { args } => tools::cargo(PROJECT, "bench", &args),
        Cli::Check => {
            let mut run = Run::start("polylogue-sinex-common", "check", &[]);
            let result = check(&mut run);
            run.fail_with(&result);
            run.finish()
        }
        Cli::Test { args } => {
            let args = test_features(args);
            let mut run = Run::start("polylogue-sinex-common", "test", &args);
            let result = run.nextest(
                "test",
                &Nextest {
                    args,
                    ..Nextest::default()
                },
            );
            run.fail_with(&result);
            run.finish()
        }
        Cli::Tools(command) => tools::tools(
            PROJECT,
            command,
            &["polylogue", "sinex"],
            &["compiler-cache", "web-shell"],
            generate,
        ),
        Cli::Compile { args } => tools::cargo(PROJECT, "compile", &args),
        Cli::Build { args } => tools::cargo(PROJECT, "build", &args),
        Cli::Coverage(options) => tools::recorded(PROJECT, "coverage", |run| {
            devkit::coverage::execute(run, &options, &[])
        }),
        Cli::Shared(command) => devkit::cli::execute("polylogue-sinex-common", command),
    }
}

fn lint(run: &mut Run) -> devkit::Result {
    run.command(
        "fmt",
        devkit::cargo_command().args(["fmt", "--all", "--", "--check"]),
    )?;
    run.step("plain-words", |_| {
        devkit::vocabulary::check(std::path::Path::new("."), "dev/plain-words.txt")
    })?;
    run.clippy(&["--all-features"], &[])
}

fn generate(check: bool) -> Result<(), String> {
    tools::generated(
        Path::new("dev/verbs.json"),
        format!("[\"{}\"]\n", tools::VERBS.join("\",\"")).as_bytes(),
        check,
    )
}

fn check(run: &mut Run) -> devkit::Result {
    run.step("generated files", |_| Ok(generate(true)?))?;
    lint(run)?;
    // Compile runtime and fixture surfaces without the workspace's all-feature
    // unification, then retain the complete clippy and conformance run below.
    for package in ["query-language", "web-shell", "devkit"] {
        run.cargo(
            &format!("minimal-{package}"),
            &[
                "check",
                "--locked",
                "-p",
                package,
                "--all-targets",
                "--no-default-features",
            ],
        )?;
    }
    // The wire vocabulary alone, as a product's pure protocol crate links
    // it; its tests exercise the runtime, so only the library is built.
    run.cargo(
        "minimal-command-surface",
        &[
            "check",
            "--locked",
            "-p",
            "command-surface",
            "--lib",
            "--no-default-features",
        ],
    )?;
    // Sinex's serde_json has no arbitrary_precision; built alone, this
    // package checks canonical-json the way Sinex links it.
    run.command(
        "plain-canonical-json",
        devkit::cargo_command()
            .args(["test", "--locked", "-p", "canonical-json-plain"])
            .env("CANONICAL_JSON_PLAIN", "1"),
    )?;
    run.cargo(
        "devkit-service-fixtures",
        &[
            "check",
            "--locked",
            "-p",
            "devkit",
            "--all-targets",
            "--no-default-features",
            "--features",
            "pg,nats",
        ],
    )?;
    run.cargo(
        "devkit-runner",
        &[
            "check",
            "--locked",
            "-p",
            "devkit",
            "--all-targets",
            "--no-default-features",
            "--features",
            "runner",
        ],
    )?;
    run.command(
        "web-shell",
        std::process::Command::new("node").args(["crates/web-shell/build.mjs", "--test"]),
    )?;
    run.nextest(
        "test",
        &Nextest {
            args: vec!["--workspace".into(), "--all-features".into()],
            junit: std::env::var_os("DEVKIT_JUNIT").map(Into::into),
            ..Nextest::default()
        },
    )
}

/// Focused test runs include the selected packages' conformance cases and generators unless
/// the caller explicitly chooses a feature configuration.
fn test_features(mut args: Vec<String>) -> Vec<String> {
    let explicit = args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| {
            matches!(
                arg.as_str(),
                "--all-features" | "--no-default-features" | "--features"
            ) || arg.starts_with("--features=")
                || arg.starts_with("-F")
        });
    if !explicit {
        args.insert(0, "--all-features".into());
    }
    args
}

#[cfg(test)]
mod tests;
