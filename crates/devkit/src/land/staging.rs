//! Deterministic squash proposals. A dispatched branch is leased to one SHA.
//! A restarted controller discovers pending work from the workflow itself.
use super::{AUTHOR, Pull, api, cmd, failure, git, output, tip, workflow};
use serde_json::Value;
use std::{
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn commit(parent: &str, tree: &str, message: &str) -> Result<String, String> {
    let date = format!("@{} +0000", git(&["show", "-s", "--format=%ct", parent])?);
    let mut git = Command::new("git");
    for role in ["AUTHOR", "COMMITTER"] {
        git.env(format!("GIT_{role}_NAME"), "Landing queue")
            .env(format!("GIT_{role}_EMAIL"), AUTHOR)
            .env(format!("GIT_{role}_DATE"), &date);
    }
    output(git.args([
        "-c",
        "commit.gpgSign=false",
        "commit-tree",
        tree,
        "-p",
        parent,
        "-m",
        message,
    ]))
    .map(|s| s.trim().into())
}

pub(super) fn squash(parent: &str, p: &Pull) -> Result<Option<String>, String> {
    let merged = Command::new("git")
        .args([
            "merge-tree",
            "--write-tree",
            "--no-messages",
            parent,
            &p.head,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    match merged.status.code() {
        Some(1) => Ok(None),
        Some(0) => commit(
            parent,
            String::from_utf8_lossy(&merged.stdout).trim(),
            &format!("#{}\n\nSource head: {}", p.number, p.head),
        )
        .map(Some),
        _ => Err(String::from_utf8_lossy(&merged.stderr).into()),
    }
}

pub(super) struct Proposal {
    pub group: Vec<usize>,
    sha: String,
    trees: Vec<String>,
    heads: Vec<String>,
}
pub(super) struct Receipt {
    pub proposal: Proposal,
    pub green: bool,
    pub id: u64,
    pub attempt: u64,
    lease: Option<(String, String)>,
}
impl Receipt {
    pub fn cleanup(self) -> Result<(), String> {
        if let Some((branch, sha)) = self.lease {
            git(&[
                "push",
                "-q",
                &format!("--force-with-lease=refs/heads/{branch}:{sha}"),
                "origin",
                "--delete",
                &branch,
            ])?;
        }
        Ok(())
    }
    pub fn diagnose(&self, repo: &str) -> Result<failure::Failure, String> {
        let base = git(&[
            "rev-parse",
            &format!("{}~{}", self.proposal.sha, self.proposal.group.len()),
        ])?;
        failure::diagnose(repo, self.id, self.attempt, &base, &self.proposal.heads)
    }
}

impl Proposal {
    pub fn build(base: &str, members: &[Pull], group: Vec<usize>) -> Result<Option<Self>, String> {
        let mut sha = base.to_owned();
        let mut trees = vec![];
        let mut heads = vec![];
        for &i in &group {
            let Some(next) = squash(&sha, &members[i])? else {
                return Ok(None);
            };
            sha = next;
            trees.push(git(&["rev-parse", &format!("{sha}^{{tree}}")])?);
            heads.push(members[i].head.clone());
        }
        Ok(Some(Self {
            group,
            sha,
            trees,
            heads,
        }))
    }

    pub fn merge(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        members: &[Pull],
    ) -> Result<(), String> {
        let mut expected = base.to_owned();
        for (&i, tree) in self.group.iter().zip(&self.trees) {
            let p = &members[i];
            let id = p.number.to_string();
            let start = Instant::now();
            loop {
                let pr = api(&format!("repos/{repo}/pulls/{id}"))?;
                if pr["head"]["sha"] != p.head
                    || pr["base"]["ref"] != branch
                    || pr["draft"] != false
                    || pr["state"] != "open"
                {
                    return Err(format!("#{id} changed before merge"));
                }
                if pr["mergeable"] == true {
                    break;
                }
                if pr["mergeable"] == false || start.elapsed() > Duration::from_secs(180) {
                    return Err(format!("#{id} not mergeable"));
                }
                thread::sleep(Duration::from_secs(10));
            }
            if tip(branch)? != expected {
                return Err(format!("{branch} moved before #{id}"));
            }
            let reply: Value = serde_json::from_str(&cmd(
                "gh",
                &[
                    "api",
                    "--method",
                    "PUT",
                    &format!("repos/{repo}/pulls/{id}/merge"),
                    "-f",
                    "merge_method=squash",
                    "-f",
                    &format!("sha={}", p.head),
                ],
            )?)
            .map_err(|e| e.to_string())?;
            if reply["merged"] != true {
                return Err(format!("merge refused for #{id}"));
            }
            expected = reply["sha"].as_str().ok_or("missing merge SHA")?.into();
            let landed = api(&format!("repos/{repo}/git/commits/{expected}"))?;
            if landed["tree"]["sha"] != *tree {
                return Err(format!("{branch} after #{id} differs from the tested tree"));
            }
            println!("merged #{id} at {expected}, verified tree {tree}");
        }
        Ok(())
    }

    // A receipt has to cover the same source heads (for protected statuses)
    // and intermediate trees (for transition checks), even after a base move.
    fn covers(&self, repo: &str, head: &str) -> Result<bool, String> {
        let mut sha = head.to_owned();
        for (tree, source) in self.trees.iter().zip(&self.heads).rev() {
            let c = api(&format!("repos/{repo}/git/commits/{sha}"))?;
            if c["tree"]["sha"] != *tree
                || c["author"]["email"] != AUTHOR
                || !c["message"]
                    .as_str()
                    .is_some_and(|m| m.lines().any(|l| l == format!("Source head: {source}")))
            {
                return Ok(false);
            }
            sha = c["parents"][0]["sha"]
                .as_str()
                .ok_or("missing parent")?
                .to_owned();
        }
        let base = git(&[
            "rev-parse",
            &format!("{}~{}^{{tree}}", self.sha, self.group.len()),
        ])?;
        Ok(api(&format!("repos/{repo}/git/commits/{sha}"))?["tree"]["sha"] == base)
    }

    pub fn check(self, repo: &str) -> Result<Receipt, String> {
        let tree = self.trees.last().ok_or("empty proposal")?;
        let prefix = format!("land-queue-v2-{tree}-");
        let runs = api(&format!(
            "repos/{repo}/actions/workflows/check.yml/runs?event=workflow_dispatch&per_page=100"
        ))?;
        for run in runs["workflow_runs"]
            .as_array()
            .ok_or("missing staging history")?
        {
            let (Some(branch), Some(head)) =
                (run["head_branch"].as_str(), run["head_sha"].as_str())
            else {
                continue;
            };
            if !branch.starts_with(&prefix)
                || !workflow::matches_run(repo, branch, head, run)
                || run["conclusion"] == "cancelled"
            {
                continue;
            }
            if !self.covers(repo, head)? {
                continue;
            }
            let live = git(&["ls-remote", "origin", &format!("refs/heads/{branch}")])?;
            let owned = live.split_whitespace().next() == Some(head);
            if !owned && !matches!(run["conclusion"].as_str(), Some("success" | "failure")) {
                continue;
            }
            println!("reusing {} for tree {tree}", run["id"]);
            return self.wait(repo, branch, head, run, owned);
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let branch = format!("{prefix}{}-{nonce}", std::process::id());
        let message = git(&["show", "-s", "--format=%B", &self.sha])?;
        let sha = commit(
            &git(&["rev-parse", &format!("{}^", self.sha)])?,
            tree,
            &format!("{message}\n\nDispatch: {nonce}"),
        )?;
        git(&[
            "push",
            "-q",
            &format!("--force-with-lease=refs/heads/{branch}:"),
            "origin",
            &format!("{sha}:refs/heads/{branch}"),
        ])?;
        cmd(
            "gh",
            &[
                "workflow",
                "run",
                "check.yml",
                "-R",
                repo,
                "--ref",
                &branch,
                "-f",
                &format!("rev={sha}"),
            ],
        )?;
        let start = Instant::now();
        loop {
            let runs = api(&format!(
                "repos/{repo}/actions/workflows/check.yml/runs?branch={branch}&event=workflow_dispatch&head_sha={sha}"
            ))?;
            if let Some(run) = runs["workflow_runs"]
                .as_array()
                .ok_or("missing runs")?
                .iter()
                .find(|r| workflow::matches_run(repo, &branch, &sha, r))
            {
                return self.wait(repo, &branch, &sha, run, true);
            }
            if start.elapsed() > Duration::from_secs(300) {
                return Err(format!("dispatch unavailable: {branch}"));
            }
            thread::sleep(Duration::from_secs(15));
        }
    }

    fn wait(
        self,
        repo: &str,
        branch: &str,
        head: &str,
        run: &Value,
        owned: bool,
    ) -> Result<Receipt, String> {
        let id = run["id"].as_u64().ok_or("missing run id")?;
        let attempt = run["run_attempt"].as_u64().ok_or("missing attempt")?;
        println!("https://github.com/{repo}/actions/runs/{id}/attempts/{attempt} on {head}");
        let start = Instant::now();
        loop {
            let result = api(&format!(
                "repos/{repo}/actions/runs/{id}/attempts/{attempt}"
            ))?;
            if !workflow::matches_run(repo, branch, head, &result)
                || result["id"] != id
                || result["run_attempt"] != attempt
            {
                return Err(format!("wrong identity for run {id}"));
            }
            if result["status"] == "completed" {
                let receipt = Receipt {
                    proposal: self,
                    green: result["conclusion"] == "success",
                    id,
                    attempt,
                    lease: owned.then(|| (branch.into(), head.into())),
                };
                if !receipt.green && result["conclusion"] != "failure" {
                    receipt.cleanup()?;
                    return Err(format!("run {id} incomplete: {}", result["conclusion"]));
                }
                return Ok(receipt);
            }
            if start.elapsed() > Duration::from_secs(4 * 3600) {
                return Err(format!("run {id} timed out"));
            }
            thread::sleep(Duration::from_secs(45));
        }
    }
}
