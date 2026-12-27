//! Build a deterministic local sequence of squashes to check, then merge its
//! pull requests through GitHub in the same order.
use super::{AUTHOR, Cycle, Pull, api, cmd, failure, gate, git, output, protection, tip};
use serde_json::Value;
use std::{process::Command, thread, time::Duration};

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
            "--name-only",
            parent,
            &p.head,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    match merged.status.code() {
        Some(1) => {
            let paths = String::from_utf8_lossy(&merged.stdout);
            eprintln!(
                "left out #{} (conflict in {}): {}",
                p.number,
                paths.lines().skip(1).collect::<Vec<_>>().join(", "),
                p.title
            );
            Ok(None)
        }
        Some(0) => commit(
            parent,
            String::from_utf8_lossy(&merged.stdout).trim(),
            &format!("#{}\n\nSource head: {}", p.number, p.head),
        )
        .map(Some),
        _ => Err(String::from_utf8_lossy(&merged.stderr).into()),
    }
}

pub(super) struct Batch {
    pub indices: Vec<usize>,
    base: String,
    sha: String,
    heads: Vec<String>,
}
pub(super) struct CheckedBatch {
    pub batch: Batch,
    pub check: gate::Check,
}
impl CheckedBatch {
    pub fn diagnose(&self, base: &str) -> Result<failure::Failure, String> {
        failure::diagnose(
            &self.check.job,
            self.check.junit.as_deref(),
            base,
            &self.batch.heads,
        )
    }
}

impl Batch {
    pub fn new(base: &str, members: &[Pull], indices: Vec<usize>, sha: String) -> Self {
        let heads = indices.iter().map(|&i| members[i].head.clone()).collect();
        Self {
            indices,
            base: base.to_owned(),
            sha,
            heads,
        }
    }

    pub fn build(
        base: &str,
        members: &[Pull],
        indices: Vec<usize>,
    ) -> Result<Option<Self>, String> {
        let mut sha = base.to_owned();
        for &i in &indices {
            let Some(next) = squash(&sha, &members[i])? else {
                return Ok(None);
            };
            sha = next;
        }
        Ok(Some(Self::new(base, members, indices, sha)))
    }

    pub fn check(self, repo: &str) -> Result<CheckedBatch, String> {
        // A current single PR is checked as submitted, so its author and the
        // queue share one result. Any other head is not the tree that lands.
        let current = self.heads.len() == 1
            && git(&["rev-parse", &format!("{}^{{tree}}", self.heads[0])])?
                == git(&["rev-parse", &format!("{}^{{tree}}", self.sha)])?;
        let commit = if current { &self.heads[0] } else { &self.sha };
        let check = gate::check(repo, commit, &self.base)?;
        Ok(CheckedBatch { batch: self, check })
    }
}

impl CheckedBatch {
    /// Squash each member through GitHub, which records the pull request as
    /// merged and keeps its title, description, author and co-authors. Every
    /// step must produce the tree of the checked chain, so the last one is the
    /// tested tree. Returns whether anything landed.
    pub fn merge(&self, cycle: &Cycle<'_>, members: &[Pull]) -> Result<bool, String> {
        protection(cycle.repo, cycle.branch)?;
        let range = format!("{}..{}", self.batch.base, self.batch.sha);
        let staged = git(&["rev-list", "--reverse", &range])?;
        let staged: Vec<_> = staged.lines().collect();
        if staged.len() != self.batch.indices.len() {
            return Err(format!("{range} does not hold one squash per member"));
        }
        let mut parent = self.batch.base.clone();
        for (&i, staged) in self.batch.indices.iter().zip(staged) {
            let p = &members[i];
            // The remaining changes are staged again on the new base.
            if !cycle.unchanged(members, &[i], &parent)? {
                eprintln!(
                    "land: #{} or {} changed before merging",
                    p.number, cycle.branch
                );
                return Ok(parent != self.batch.base);
            }
            // Only the next head to merge carries the batch's result.
            gate::publish(cycle.repo, &p.head, &self.check)?;
            let sha = squash_merge(cycle, p)?;
            let landed = api(&format!("repos/{}/git/commits/{sha}", cycle.repo))?;
            let tree = git(&["rev-parse", &format!("{staged}^{{tree}}")])?;
            if landed["tree"]["sha"] != tree || landed["parents"][0]["sha"] != parent {
                return Err(format!(
                    "{} after #{} differs from the tested chain",
                    cycle.branch, p.number
                ));
            }
            println!("merged #{} at {sha}, verified tree {tree}", p.number);
            parent = sha;
        }
        Ok(true)
    }
}

// GitHub refuses a merge while it still computes mergeability on a base that
// just moved. That refusal is definite, so it is safe to ask again.
fn awaits_mergeability(error: &str) -> bool {
    error.contains("HTTP 405")
        && (error.contains("Base branch was modified") || error.contains("not mergeable"))
}

fn squash_merge(cycle: &Cycle<'_>, p: &Pull) -> Result<String, String> {
    let path = format!("repos/{}/pulls/{}", cycle.repo, p.number);
    let mut delays = [2, 4, 8, 16].into_iter();
    let response = loop {
        // The endpoint compares the exact submitted head.
        let response = cmd(
            "gh",
            &[
                "api",
                "--method",
                "PUT",
                &format!("{path}/merge"),
                "-f",
                "merge_method=squash",
                "-f",
                &format!("sha={}", p.head),
            ],
        );
        match (&response, delays.next()) {
            (Err(error), Some(delay)) if awaits_mergeability(error) => {
                thread::sleep(Duration::from_secs(delay));
            }
            _ => break response,
        }
    };
    let error = match response
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()))
    {
        Ok(reply) => match (reply["merged"].as_bool(), reply["sha"].as_str()) {
            (Some(true), Some(sha)) => return Ok(sha.to_owned()),
            (Some(false), _) => return Err(format!("merge refused for #{}", p.number)),
            _ => format!("unconfirmed merge of #{}", p.number),
        },
        Err(error) => error,
    };
    // A lost reply is not permission to merge again. Look for its result.
    let pr = api(&path)?;
    match pr["merge_commit_sha"].as_str() {
        Some(sha)
            if pr["merged"] == true
                && pr["head"]["sha"] == p.head
                && pr["base"]["ref"] == cycle.branch
                && tip(cycle.branch)? == sha =>
        {
            Ok(sha.to_owned())
        }
        _ => Err(error),
    }
}

#[cfg(test)]
mod tests;
