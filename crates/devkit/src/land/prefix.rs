//! Type-check all proper prefixes in one verification slot. The signed gate
//! covers the combined tree. No status is posted until both have finished.
use super::{Job, output};
use crate::select::Workspace;
use serde_json::Value;
use std::{env, path::Path, process::Command, time::Instant};

// Distinguish a completed compiler rejection from a killed job or an
// infrastructure failure. The queue admits at most eight requests.
const REJECTED: u8 = 40;

pub(super) enum Check {
    Passed(Option<Job>),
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
    let mut parent = base;
    for (index, sha) in prefixes.iter().enumerate() {
        let start = Instant::now();
        if git(&["show", "-s", "--format=%P", sha])? != parent {
            return Err(format!("unexpected prefix parent for {sha}"));
        }
        git(&["checkout", "--quiet", "--detach", sha])?;
        let workspace = Workspace::read(root)?;
        let selection = workspace.changed(base)?;
        let mut command = compiler();
        command
            .current_dir(root)
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_INCREMENTAL", "1")
            .env("AGENTCTL_CHECKOUT_HEAD", sha);
        match workspace.packages_to_build(&selection) {
            Some(packages) if !packages.is_empty() => {
                for package in packages {
                    command.args(["-p", &package]);
                }
            }
            _ => {
                command.arg("--workspace");
            }
        }
        let status = command.arg("--tests").status().map_err(|e| e.to_string())?;
        if git(&["rev-parse", "HEAD"])? != *sha
            || !git(&["status", "--porcelain", "--untracked-files=all"])?.is_empty()
        {
            return Err(format!("prefix {sha} failed or changed during compilation"));
        }
        if status.code() == Some(1) {
            eprintln!("compiler rejected prefix {sha}");
            return Ok(REJECTED + index as u8);
        }
        if !status.success() {
            return Err(format!("prefix compiler interrupted: {status}"));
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
