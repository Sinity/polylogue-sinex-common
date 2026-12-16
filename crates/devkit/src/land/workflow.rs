//! The check workflow posts successful staging results and looks them up
//! again on a push. A red prefix is not evidence against any one head.
use super::{AUTHOR, cmd};
use serde_json::Value;

fn env(key: &str) -> Result<String, String> {
    std::env::var(key).map_err(|error| format!("{key}: {error}"))
}

fn get(repo: &str, path: &str) -> Result<Value, String> {
    let body = cmd("gh", &["api", &format!("repos/{repo}/{path}")])?;
    serde_json::from_str(&body).map_err(|error| format!("{path}: {error}"))
}

fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|s| is_sha(s))
        .ok_or_else(|| "missing or invalid SHA".to_owned())
}

pub(super) fn matches_run(repo: &str, branch: &str, sha: &str, run: &Value) -> bool {
    is_sha(sha)
        && branch.starts_with("land-queue-")
        && run["path"] == ".github/workflows/check.yml"
        && run["event"] == "workflow_dispatch"
        && ["repository", "head_repository"].iter().all(|&field| {
            run[field]["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(repo))
        })
        && run["head_branch"] == branch
        && run["head_sha"] == sha
        && run["display_title"] == format!("Staging {sha}")
}

fn passed(run: &Value) -> bool {
    run["status"] == "completed" && run["conclusion"] == "success"
}

fn staged(repo: &str, push: &str) -> Result<(), String> {
    let branch = env("GITHUB_REF_NAME")?;
    let pulls = get(repo, &format!("commits/{push}/pulls"))?;
    let merged: Vec<_> = pulls
        .as_array()
        .ok_or("missing pull requests")?
        .iter()
        .filter(|pr| {
            pr["merged_at"].is_string()
                && pr["merge_commit_sha"] == push
                && pr["base"]["ref"] == branch
        })
        .filter_map(|pr| pr["number"].as_u64().map(|n| format!("#{n}")))
        .collect();
    if merged.is_empty() {
        return Ok(());
    }
    let commit = get(repo, &format!("git/commits/{push}"))?;
    let tree = sha(&commit["tree"]["sha"])?;
    // GitHub's status filter can omit successes. Inspect both the listing
    // and the exact attempt before authorizing reuse.
    let runs = get(
        repo,
        "actions/workflows/check.yml/runs?event=workflow_dispatch&per_page=100",
    )?;
    for run in runs["workflow_runs"]
        .as_array()
        .ok_or("missing workflow runs")?
    {
        let (Some(id), Some(attempt), Some(head), Some(reference)) = (
            run["id"].as_u64(),
            run["run_attempt"].as_u64(),
            run["head_sha"].as_str(),
            run["head_branch"].as_str(),
        ) else {
            continue;
        };
        if !passed(run) || !matches_run(repo, reference, head, run) {
            continue;
        }
        // The listing often supplies the message. Eliminate unrelated
        // batches without an API request per staging commit.
        let is_member = |message: &str| {
            merged
                .iter()
                .any(|pr| Some(pr.as_str()) == message.lines().next())
        };
        if run["head_commit"]["message"]
            .as_str()
            .is_some_and(|msg| !is_member(msg))
        {
            continue;
        }
        let candidate = get(repo, &format!("git/commits/{head}"))?;
        if candidate["tree"]["sha"] != tree || !candidate["message"].as_str().is_some_and(is_member)
        {
            continue;
        }
        let key = format!("{id}/attempts/{attempt}");
        let exact = get(repo, &format!("actions/runs/{key}"))?;
        if exact["id"] == id
            && exact["run_attempt"] == attempt
            && passed(&exact)
            && matches_run(repo, reference, head, &exact)
        {
            println!("{key}");
            break;
        }
    }
    Ok(())
}

fn mark(repo: &str, staging: &str) -> Result<(), String> {
    let mut commit = get(repo, &format!("git/commits/{staging}"))?;
    let tree = sha(&commit["tree"]["sha"])?.to_owned();
    // Validate the whole chain before posting the first successful status.
    let mut heads = Vec::new();
    while commit["author"]["email"] == AUTHOR {
        let message = commit["message"]
            .as_str()
            .ok_or("missing staging message")?;
        let mut sources = message
            .lines()
            .filter_map(|line| line.strip_prefix("Source head: "));
        let head = sources
            .next()
            .filter(|s| is_sha(s))
            .ok_or("invalid source head")?;
        if sources.next().is_some() || heads.iter().any(|h| h == head) {
            return Err("ambiguous staging member".into());
        }
        heads.push(head.to_owned());
        let [parent] = commit["parents"]
            .as_array()
            .ok_or("missing staging parents")?
            .as_slice()
        else {
            return Err("expected one parent per staging commit".into());
        };
        commit = get(repo, &format!("git/commits/{}", sha(&parent["sha"])?))?;
    }
    if heads.is_empty() {
        return Err(format!("{staging} is not a staging commit"));
    }
    let server = env("GITHUB_SERVER_URL")?;
    let id = env("GITHUB_RUN_ID")?;
    let attempt = env("GITHUB_RUN_ATTEMPT")?;
    let url = format!("{server}/{repo}/actions/runs/{id}/attempts/{attempt}");
    let description =
        format!("full check passed on merged tree {tree:.12} (staging {staging:.10})");
    for head in heads {
        cmd(
            "gh",
            &[
                "api",
                "--method",
                "POST",
                &format!("repos/{repo}/statuses/{head}"),
                "-f",
                "state=success",
                "-f",
                "context=check",
                "-f",
                &format!("description={description}"),
                "-f",
                &format!("target_url={url}"),
            ],
        )?;
        println!("check success on {head:.10}: {description}");
    }
    Ok(())
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let repo = env("GITHUB_REPOSITORY")?;
    let commit = env("GITHUB_SHA")?;
    if !is_sha(&commit) {
        return Err("invalid GITHUB_SHA".into());
    }
    match args {
        [mode] if mode == "--staged" => staged(&repo, &commit),
        [mode, state] if mode == "--mark" && state == "success" => mark(&repo, &commit),
        [mode, state] if mode == "--mark" && state == "failure" => Ok(()),
        _ => Err("expected --staged or --mark success|failure".into()),
    }
}
