//! Development commands with the same meaning in each workspace.
use crate::{Run, TestStatus};
use std::{
    fs,
    path::Path,
    process::{Command, ExitCode},
};

pub const VERBS: &[&str] = &[
    "lint",
    "test",
    "check",
    "compile",
    "build",
    "run",
    "bench",
    "lab",
    "gen",
    "doctor",
    "reproduce",
    "coverage",
    "vm",
    "fuzz",
];

#[derive(Debug, clap::Subcommand)]
pub enum Tools {
    /// Check the pinned development tools and locked dependency graph.
    Doctor,
    /// Rerun failed JUnit cases of a hosted check on its exact tree.
    Reproduce { run: u64 },
    /// Execute a prebuilt command on a private copy of product state.
    Lab {
        #[arg(long,value_parser=["polylogue","sinex"])]
        product: Option<String>,
        #[arg(required = true, last = true)]
        command: Vec<String>,
    },
    /// Refresh generated files, or compare without writing.
    Gen {
        #[arg(long)]
        check: bool,
    },
    /// List, run or replay the workspace's fuzz targets.
    #[command(subcommand)]
    Fuzz(crate::fuzz::Fuzz),
    /// Build exported Nix checks and retain each scenario log.
    Vm(crate::vm::Vm),
}

/// Generation deliberately changes the checkout, so it has no immutable test receipt.
pub fn tools(
    project: &str,
    command: Tools,
    scenarios: &[&str],
    generate: impl FnOnce(bool) -> Result<(), String>,
) -> ExitCode {
    let result = match command {
        Tools::Gen { check } => generate(check),
        Tools::Reproduce { run } => reproduce(run),
        Tools::Doctor => doctor(),
        Tools::Lab { product, command } => {
            let product = product.as_deref().unwrap_or(project);
            if !matches!(product, "polylogue" | "sinex")
                || (project != "polylogue-sinex-common" && product != project)
            {
                Err("choose the product's own lab, or specify --product in common".into())
            } else {
                status(
                    Command::new("labd")
                        .args(["run", product, "--"])
                        .args(command),
                )
            }
        }
        Tools::Vm(options) => {
            return recorded(project, "vm", |run| {
                crate::vm::execute(run, &options, scenarios)
            });
        }
        Tools::Fuzz(options) => {
            return recorded(project, "fuzz", |run| crate::fuzz::execute(run, &options));
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("FAIL {error}");
            ExitCode::FAILURE
        }
    }
}

pub fn cargo(project: &str, verb: &str, args: &[String]) -> ExitCode {
    recorded(project, verb, |run| {
        let subcommand = if verb == "compile" { "check" } else { verb };
        run.command(
            verb,
            crate::cargo_command()
                .args([subcommand, "--locked"])
                .args(args),
        )?;
        Ok(())
    })
}

pub fn recorded(
    project: &str,
    name: &str,
    steps: impl FnOnce(&mut Run) -> Result<(), String>,
) -> ExitCode {
    let mut run = Run::start(project, name, &std::env::args().skip(2).collect::<Vec<_>>());
    let result = steps(&mut run);
    run.fail_with(&result);
    run.finish()
}

fn status(command: &mut Command) -> Result<(), String> {
    let status = command.status().map_err(|e| format!("{command:?}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command:?}: {status}"))
    }
}

pub fn output(command: &mut Command) -> Result<Vec<u8>, String> {
    let out = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{command:?}: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}

pub fn generated(path: &Path, contents: &[u8], check: bool) -> Result<(), String> {
    if fs::read(path)
        .as_deref()
        .is_ok_and(|prior| prior == contents)
    {
        return Ok(());
    }
    if check {
        return Err(format!("{} is stale; run cargo xtask gen", path.display()));
    }
    use std::io::Write;
    let parent = path.parent().ok_or("missing output directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(contents).map_err(|e| e.to_string())?;
    if let Ok(metadata) = fs::metadata(path) {
        file.as_file()
            .set_permissions(metadata.permissions())
            .map_err(|e| e.to_string())?;
    }
    file.persist(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}

fn doctor() -> Result<(), String> {
    for program in [
        "rustc",
        "cargo",
        "rustfmt",
        "cargo-nextest",
        "mold",
        "sccache",
    ] {
        status(Command::new(program).arg("--version"))?;
    }
    output(crate::cargo_command().args(["metadata", "--locked", "--format-version", "1"]))?;
    println!(
        "compiler wrapper: {}",
        std::env::var("RUSTC_WRAPPER").unwrap_or_else(|_| "disabled".into())
    );
    Ok(())
}

fn reproduce(id: u64) -> Result<(), String> {
    let id = id.to_string();
    let sha = output(
        Command::new("gh").args(["run", "view", &id, "--json", "headSha", "--jq", ".headSha"]),
    )?;
    let sha = std::str::from_utf8(&sha).map_err(|e| e.to_string())?.trim();
    let hosted = output(Command::new("gh").args([
        "api",
        &format!("repos/{{owner}}/{{repo}}/commits/{sha}"),
        "--jq",
        ".commit.tree.sha",
    ]))?;
    let expected = std::str::from_utf8(&hosted)
        .map_err(|e| e.to_string())?
        .trim();
    let tree = crate::Tree::observe(Path::new("."));
    if tree.dirty.is_some()
        || tree.observation_error.is_some()
        || tree.git_tree.as_deref() != Some(expected)
    {
        return Err(format!(
            "hosted run {id} requires a clean checkout of {sha}"
        ));
    }
    let dir = crate::run::RunTemp::new()?;
    status(
        Command::new("gh")
            .args(["run", "download", &id, "-p", "junit-*", "-D"])
            .arg(dir.path()),
    )?;
    let mut terms = std::collections::BTreeSet::new();
    reports(dir.path(), &mut terms).map_err(|e| e.to_string())?;
    if terms.is_empty() {
        return Err(format!("run {id} has no failed JUnit cases"));
    }
    status(crate::cargo_command().args([
        "xtask",
        "test",
        "-E",
        &terms.into_iter().collect::<Vec<_>>().join(" | "),
    ]))
}

fn reports(path: &Path, terms: &mut std::collections::BTreeSet<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            reports(&path, terms)?
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "xml") {
            for case in
                crate::junit::outcomes(&fs::read_to_string(path)?).map_err(std::io::Error::other)?
            {
                if case.status == TestStatus::Failed {
                    let escape = |s: &str| {
                        s.replace('\\', "\\\\")
                            .replace(')', "\\)")
                            .replace('(', "\\(")
                            .replace(',', "\\,")
                    };
                    terms.insert(format!(
                        "(binary_id(={}) & test(={}))",
                        escape(&case.binary),
                        escape(&case.name)
                    ));
                }
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests;
