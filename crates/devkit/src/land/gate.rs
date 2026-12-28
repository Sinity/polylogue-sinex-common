//! AgentCTL owns signing and verifies signed results against its host key. Never
//! accept a GitHub status, a caller-supplied result, or a tree alone.
use super::{Job, cmd, failure::ending, git};
use serde_json::Value;
use std::{path::PathBuf, process::Command};

pub(super) const CONTEXT: &str = "local-check";
#[derive(Clone)]
pub(super) struct Check {
    pub commit: String,
    pub attempt: Option<u64>,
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
            let why = ending(&job);
            println!("job {job} was interrupted{why}; checking {commit:.12} again");
            invoke(&project, commit, Some(base), false)?
                .map_err(|job| format!("job {job} interrupted twice{}", ending(&job)))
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
        .map_err(|job| format!("job {job} was interrupted{}", ending(&job)))?;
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
    let expected = base.map(|b| git(&["merge-base", commit, b])).transpose()?;
    if report.get("error").is_none() && report.get("base") != Some(&serde_json::json!(expected)) {
        return Err("gate checked another base".into());
    }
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
        attempt: report["attempt"].as_u64(),
        job,
        junit,
        digest,
    }))
}

// Both hashes fit the status description. The second also binds the actual
// parent (which GitHub assigns only after the previous squash).
fn description(digest: &str, scope: &Value) -> String {
    format!("{digest} {}", blake3::hash(scope.to_string().as_bytes()))
}

/// Marks `head` as covered by `check`: the checked commit itself, or a member
/// of the checked batch that the caller merges next.
pub(super) fn publish(repo: &str, head: &str, check: &Check, scope: &Value) -> Result<(), String> {
    let digest = check.digest.as_ref().ok_or("no verified result")?;
    let description = description(digest, scope);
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
    // A successful POST can already have been superseded. Only the current
    // value can confirm publication, including after a lost response.
    // Only absence on the right head can mean our write is still invisible.
    // A competing result must stop publication immediately.
    let path = format!("repos/{repo}/commits/{head}/status");
    let combined = super::read_after_write(&path, |current| {
        current["sha"] == head
            && current["statuses"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|row| row["context"] != CONTEXT))
    })?;
    let response = combined["statuses"]
        .as_array()
        .filter(|_| combined["sha"] == head)
        .and_then(|rows| rows.iter().find(|row| row["context"] == CONTEXT))
        .ok_or_else(|| {
            response
                .err()
                .unwrap_or_else(|| "missing current status".to_owned())
        })?;
    if response["context"] != CONTEXT
        || response["state"] != "success"
        || response["description"] != description
    {
        return Err("status publication not confirmed".into());
    }
    println!("{CONTEXT} {head} job {} {digest}", check.job);
    Ok(())
}

// Do not overwrite another publisher's newer result.
pub(super) fn withdraw(repo: &str, head: &str, intent: &Value, reason: &str) -> Result<(), String> {
    let combined = super::api(&format!("repos/{repo}/commits/{head}/status"))?;
    let expected = description(
        intent["digest"].as_str().ok_or("missing digest")?,
        &intent["scope"],
    );
    if combined["sha"] != head {
        return Err("unexpected status head".into());
    }
    if combined["statuses"].as_array().is_some_and(|rows| {
        rows.iter().any(|r| {
            r["context"] == CONTEXT && r["state"] == "success" && r["description"] == expected
        })
    }) {
        cmd(
            "gh",
            &[
                "api",
                "--method",
                "POST",
                &format!("repos/{repo}/statuses/{head}"),
                "-f",
                "state=pending",
                "-f",
                &format!("context={CONTEXT}"),
                "-f",
                &format!("description={reason}. Waiting for a fresh landing check."),
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
