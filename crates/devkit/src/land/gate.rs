//! AgentCTL owns signing and verifies signed results against its host key. Never
//! accept a GitHub status, a caller-supplied result, or a tree alone.
use super::{Job, cmd, git};
use serde_json::Value;
use std::{path::PathBuf, process::Command};

pub(super) const CONTEXT: &str = "local-check";
#[derive(Clone)]
pub(super) struct Check {
    commit: String,
    pub job: Job,
    pub junit: Option<PathBuf>,
    pub digest: Option<String>,
}

/// The merge check of `commit` against `base`, the tip it would land on.
/// A check the host interrupted (killed under memory pressure, timed out,
/// cancelled) says nothing about the commit, so it runs once more before the
/// queue gives up on it. The host keeps no interrupted result, so the second
/// request runs again on its own, and a verdict another caller completed in
/// between is reused rather than discarded.
pub(super) fn check(repo: &str, commit: &str, base: &str) -> Result<Check, String> {
    let project = repo
        .split_once('/')
        .ok_or("missing repository")?
        .1
        .replace('-', "_");
    match invoke(&project, commit, Some(base), false)? {
        Ok(check) => Ok(check),
        Err(job) => {
            println!("job {job} was interrupted; checking {commit:.12} again");
            invoke(&project, commit, Some(base), false)?
                .map_err(|job| format!("job {job} interrupted twice"))
        }
    }
}

pub(super) fn reproduce(project: &str, reference: &Job) -> Result<(), String> {
    let job: Value = serde_json::from_str(&cmd(
        "agentctl",
        &[
            "job",
            "get",
            &reference.task.to_string(),
            "--job-id",
            &reference.id,
            "--json",
        ],
    )?)
    .map_err(|e| e.to_string())?;
    let project = project.replace('-', "_");
    let commit = replay_commit(&project, reference, &job)?;
    let base = job["gate_base"].as_str();
    let check = invoke(&project, commit, base, true)?
        .map_err(|job| format!("job {job} was interrupted"))?;
    if check.digest.is_some() {
        println!("check passed on {commit}, job {}", check.job);
        Ok(())
    } else {
        Err(format!("check failed on {commit}, job {}", check.job))
    }
}

fn replay_commit<'a>(project: &str, reference: &Job, job: &'a Value) -> Result<&'a str, String> {
    if job["task_id"] != reference.task
        || job["job_id"] != reference.id
        || job["project"] != project
        || job["operation"] != "gate_check"
    {
        return Err("expected a local gate job for this project".into());
    }
    job["gate_commit"]
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "missing gate commit".into())
}

/// `Ok(Err(job))` is a check that did not finish.
type Outcome = Result<Result<Check, Job>, String>;

fn invoke(project: &str, commit: &str, base: Option<&str>, fresh: bool) -> Outcome {
    let tree = git(&["rev-parse", &format!("{commit}^{{tree}}")])?;
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut command = Command::new("agentctl");
    command
        .args(["gate", "check", "--project"])
        .arg(root)
        .args(["--commit", commit]);
    if let Some(base) = base {
        command.args(["--base", base]);
    }
    command.arg("--json");
    if fresh {
        command.arg("--fresh");
    }
    let out = command.output().map_err(|e| e.to_string())?;
    let report: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "gate returned no valid result: {e}: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })?;
    parse(project, commit, &tree, out.status.code(), &report)
}

fn parse(project: &str, commit: &str, tree: &str, code: Option<i32>, report: &Value) -> Outcome {
    if let Some(e) = report["error"].as_str() {
        return Err(e.into());
    }
    if report["project"] != project || report["commit"] != commit || report["tree"] != tree {
        return Err("gate did not check the requested project, commit and tree".into());
    }
    let job = Job::new(
        report["task_id"].as_u64().ok_or("missing task number")?,
        report["job_id"].as_str().ok_or("missing gate job")?,
    )?;
    let junit = report["junit_path"].as_str().map(PathBuf::from);
    let digest = match (
        code,
        report["outcome"].as_str(),
        report["verified"].as_bool(),
    ) {
        (Some(0), Some("success"), Some(true)) => {
            if !report["signature"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
                || !report["lock_sha256"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            {
                return Err("missing host signature or Nix lock identity".into());
            }
            let digest = report["digest"]
                .as_str()
                .filter(|s| {
                    s.strip_prefix("sha256:").is_some_and(|hex| {
                        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                })
                .ok_or("invalid result digest")?;
            Some(digest.to_owned())
        }
        (Some(4), Some("failure"), Some(false)) => None,
        (Some(4), Some("incomplete"), Some(false)) => return Ok(Err(job)),
        _ => return Err(format!("job {job} unverified")),
    };
    Ok(Ok(Check {
        commit: commit.into(),
        job,
        junit,
        digest,
    }))
}

/// Marks `head` as covered by `check`: the checked commit itself, or a member
/// of the checked batch that the caller merges next.
pub(super) fn publish(repo: &str, head: &str, check: &Check) -> Result<(), String> {
    let digest = check.digest.as_ref().ok_or("no verified result")?;
    // A batch member's status names the checked commit, not the member.
    let description = format!("Host verified {:.12} · {digest}", check.commit);
    let response = cmd(
        "gh",
        &[
            "api",
            "--method",
            "POST",
            &format!("repos/{repo}/statuses/{head}"),
            "-f",
            "state=success",
            "-f",
            &format!("context={CONTEXT}"),
            "-f",
            &format!("description={description}"),
        ],
    )
    .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()));
    let response = match response {
        Ok(status) => status,
        Err(error) => {
            // Confirm only the current status for this verified result.
            // Historical successes cannot override a newer failure.
            let combined = super::api(&format!("repos/{repo}/commits/{head}/status"))?;
            if combined["sha"] != head {
                return Err(error);
            }
            combined["statuses"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["context"] == CONTEXT))
                .cloned()
                .ok_or(error)?
        }
    };
    if response["context"] != CONTEXT
        || response["state"] != "success"
        || response["description"] != description
    {
        return Err("status publication not confirmed".into());
    }
    println!("{CONTEXT} {head} job {} {digest}", check.job);
    Ok(())
}

#[cfg(test)]
mod tests;
