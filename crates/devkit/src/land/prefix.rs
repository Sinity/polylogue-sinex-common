//! Type-check all proper prefixes in one verification slot. The signed gate
//! covers the combined tree. No status is posted until both have finished.
use super::{Job, output};
use crate::select::Workspace;
use serde_json::Value;
use std::{env, path::Path, process::Command, time::Instant};

pub(super) fn check(base: &str, staged: &[&str]) -> Result<Option<Job>, String> {
    let Some((_, prefixes)) = staged.split_last() else {
        return Err("empty batch".into());
    };
    if prefixes.is_empty() {
        return Ok(None);
    }
    let source = env::current_dir().map_err(|e| e.to_string())?;
    let executable = env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new("agentctl");
    command
        .args(["job", "start", "--project"])
        .arg(&source)
        .args(["--snapshot", "--wait", "--json", "exec", "--"])
        .arg(executable)
        .args(["land", "--prefixes"])
        .arg(&source)
        .arg(base)
        .args(prefixes);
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
    if !response.status.success()
        || report["operation"] != "exec"
        || report["phase"] != "succeeded"
        || report["exit_code"] != 0
    {
        return Err(format!(
            "prefix type-check failed or interrupted: job {job}"
        ));
    }
    Ok(Some(job))
}

// Called by the queue's own xtask in the slot. The product's compile command
// supplies any services needed by its compiler (notably Sinex's SQLx schema).
pub(super) fn compile(source: &Path, base: &str, prefixes: &[String]) -> Result<(), String> {
    if prefixes.is_empty()
        || std::iter::once(base)
            .chain(prefixes.iter().map(String::as_str))
            .any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("expected exact base and prefix commits".into());
    }
    let slot = env::current_dir().map_err(|e| e.to_string())?;
    let target =
        env::var_os("CARGO_TARGET_DIR").map_or_else(|| slot.join("target"), |p| slot.join(p));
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
    for sha in prefixes {
        let start = Instant::now();
        if git(&["show", "-s", "--format=%P", sha])? != parent {
            return Err(format!("unexpected prefix parent for {sha}"));
        }
        git(&["checkout", "--quiet", "--detach", sha])?;
        let workspace = Workspace::read(root)?;
        let selection = workspace.changed(base)?;
        let mut command = Command::new(env::current_exe().map_err(|e| e.to_string())?);
        command
            .current_dir(root)
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_INCREMENTAL", "1")
            .env("AGENTCTL_CHECKOUT_HEAD", sha)
            .arg("compile");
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
        if !status.success()
            || git(&["rev-parse", "HEAD"])? != *sha
            || !git(&["status", "--porcelain", "--untracked-files=all"])?.is_empty()
        {
            return Err(format!("prefix {sha} failed or changed during compilation"));
        }
        eprintln!(
            "checked prefix {sha} in {:.2}s",
            start.elapsed().as_secs_f64()
        );
        parent = sha;
    }
    Ok(())
}
