//! Type-check all proper prefixes in one verification slot. The signed gate
//! covers the combined tree. No status is posted until both have finished.
use super::{Job, output};
use crate::{run::RESULT_ENV, select::Workspace};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};

// The job's exit codes for what the compiler said. Any other failure is an
// interruption: a killed job, a failed download, a full disk or a database
// that did not start says nothing about a change. The queue admits at most
// eight requests.
const PARENT_BROKEN: u8 = 39;
const REJECTED: u8 = 40;

pub(super) enum Check {
    Passed(Option<Job>),
    /// A prefix does not compile, and neither does the tree before it, so
    /// this says nothing against the change it adds.
    ParentBroken(Job),
    /// The compiler rejects this prefix and accepts the one before it.
    Failed(usize, Job),
}

pub(super) fn check(base: &str, staged: &[&str]) -> Result<Check, String> {
    let Some((_, prefixes)) = staged.split_last() else {
        return Err("empty batch".into());
    };
    if prefixes.is_empty() {
        return Ok(Check::Passed(None));
    }
    let source = env::current_dir().map_err(|e| e.to_string())?;
    // Use the controller checkout's managed target, independent of which
    // verification slot runs this job. Its lifecycle follows that checkout.
    let target =
        env::var_os("CARGO_TARGET_DIR").map_or_else(|| source.join("target"), |p| source.join(p));
    let executable = env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new("agentctl");
    command
        .args(["job", "start", "--project"])
        .arg(&source)
        .args(["--snapshot", "--wait", "--json", "exec", "--"])
        .arg(executable)
        .args(["land", "--prefixes"])
        .arg(&source)
        .arg(target)
        .arg(base)
        .args(prefixes);
    for attempt in 0..2 {
        let response = command.output().map_err(|e| e.to_string())?;
        let report: Value = serde_json::from_slice(&response.stdout).map_err(|e| {
            format!(
                "no prefix job result: {e}: {}",
                String::from_utf8_lossy(&response.stderr)
            )
        })?;
        let job = Job::new(
            report["task_id"].as_u64().ok_or("missing prefix task")?,
            report["job_id"].as_str().ok_or("missing prefix job")?,
        )?;
        if report["operation"] != "exec" || report["terminal"] != true {
            return Err(format!("unconfirmed prefix job {job}"));
        }
        if response.status.success() && report["phase"] == "succeeded" && report["exit_code"] == 0 {
            return Ok(Check::Passed(Some(job)));
        }
        if report["phase"] == "failed" && report["exit_code"] == PARENT_BROKEN {
            return Ok(Check::ParentBroken(job));
        }
        if report["phase"] == "failed"
            && let Some(index) = report["exit_code"]
                .as_u64()
                .and_then(|code| code.checked_sub(REJECTED.into()))
            && index < prefixes.len() as u64
        {
            return Ok(Check::Failed(index as usize, job));
        }
        if attempt == 1 {
            return Err(format!("prefix check interrupted twice, last job {job}"));
        }
        eprintln!("prefix job {job} interrupted, retrying");
    }
    unreachable!()
}

// Called by the queue's own xtask in the slot. The product's compile command
// supplies any services needed by its compiler (notably Sinex's SQLx schema).
pub(crate) fn compile(
    source: &Path,
    target: &Path,
    base: &str,
    prefixes: &[String],
) -> Result<u8, String> {
    if prefixes.is_empty()
        || prefixes.len() > 7
        || std::iter::once(base)
            .chain(prefixes.iter().map(String::as_str))
            .any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("expected exact base and prefix commits".into());
    }
    let executable = env::current_exe().map_err(|e| e.to_string())?;
    check_in_clone(source, base, prefixes, target, || {
        let mut command = Command::new(&executable);
        command.arg("compile");
        command
    })
}

fn check_in_clone(
    source: &Path,
    base: &str,
    prefixes: &[String],
    controller_target: &Path,
    compiler: impl Fn() -> Command,
) -> Result<u8, String> {
    // Cargo can reuse a newer artifact for a different checkout with the
    // same relative workspace paths. Never write into the slot's own profile.
    let target = controller_target.join("prefixes");
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let root = temp.path();
    output(
        Command::new("git")
            .args(["clone", "--quiet", "--shared", "--no-checkout", "--"])
            .arg(source)
            .arg(root),
    )?;
    let git = |args: &[&str]| {
        output(Command::new("git").current_dir(root).args(args)).map(|s| s.trim().to_owned())
    };
    // Whether the compiler accepts `packages` as they are at `sha`.
    let accepts = |sha: &str, packages: &Option<BTreeSet<String>>| -> Result<bool, String> {
        git(&["checkout", "--quiet", "--detach", sha])?;
        let workspace = Workspace::read(root)?;
        let mut command = compiler();
        command
            .current_dir(root)
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_INCREMENTAL", "1")
            .env("AGENTCTL_CHECKOUT_HEAD", sha)
            .env(RESULT_ENV, "json");
        // A package the change adds does not exist before it.
        let selected: Vec<_> = workspace
            .members()
            .map(|(name, _)| name)
            .filter(|name| packages.as_ref().is_some_and(|p| p.contains(*name)))
            .flat_map(|name| ["-p", name])
            .collect();
        if selected.is_empty() {
            command.arg("--workspace");
        }
        let run = command
            .args(selected)
            .arg("--tests")
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| e.to_string())?;
        if git(&["rev-parse", "HEAD"])? != sha
            || !git(&["status", "--porcelain", "--untracked-files=all"])?.is_empty()
        {
            return Err(format!("{sha} changed during compilation"));
        }
        if run.status.success() {
            return Ok(true);
        }
        let result = String::from_utf8_lossy(&run.stdout);
        let errors = result
            .lines()
            .next_back()
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .and_then(|result| result["compiler_errors"].as_u64());
        match (run.status.code(), errors) {
            (Some(1), Some(1..)) => Ok(false),
            _ => Err(format!("compiling {sha} was interrupted: {}", run.status)),
        }
    };
    let mut parent = base;
    for (index, sha) in prefixes.iter().enumerate() {
        let start = Instant::now();
        if git(&["show", "-s", "--format=%P", sha])? != parent {
            return Err(format!("unexpected prefix parent for {sha}"));
        }
        git(&["checkout", "--quiet", "--detach", sha])?;
        let workspace = Workspace::read(root)?;
        let packages = workspace.packages_to_build(&workspace.changed(base)?);
        // Blame a change only if the compiler accepts the tree without it and
        // rejects the tree with it again.
        if !accepts(sha, &packages)? {
            if !accepts(parent, &packages)? {
                eprintln!("neither {sha} nor {parent} before it compiles");
                return Ok(PARENT_BROKEN);
            }
            if !accepts(sha, &packages)? {
                eprintln!("the compiler rejects prefix {sha} and accepts {parent}");
                return Ok(REJECTED + index as u8);
            }
        }
        eprintln!(
            "checked prefix {sha} in {:.2}s",
            start.elapsed().as_secs_f64()
        );
        parent = sha;
    }
    Ok(0)
}

#[cfg(test)]
mod tests;
