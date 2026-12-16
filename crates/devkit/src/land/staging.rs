//! Deterministic local proposals. Only the protected PR merge updates the remote.
use super::{AUTHOR, Pull, api, cmd, failure, gate, git, output, tip};
use serde_json::Value;
use std::{
    process::Command,
    thread,
    time::{Duration, Instant},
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
pub(super) struct CheckedProposal {
    pub proposal: Proposal,
    pub check: gate::Check,
}
impl CheckedProposal {
    pub fn diagnose(&self, base: &str) -> Result<failure::Failure, String> {
        failure::diagnose(
            &self.check.job,
            self.check.junit.as_deref(),
            base,
            &self.proposal.heads,
        )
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

    pub fn check(self, repo: &str, proofs: &[gate::Check]) -> Result<CheckedProposal, String> {
        // A verified head check can also prove the proposal when its tree
        // is unchanged. It cannot authorize another head's status.
        let tree = self.trees.last().ok_or("empty proposal")?;
        let check = if self.heads.len() == 1
            && git(&["rev-parse", &format!("{}^{{tree}}", self.heads[0])])? == *tree
        {
            proofs[self.group[0]].clone()
        } else {
            gate::check(repo, &self.sha)?
        };
        Ok(CheckedProposal {
            proposal: self,
            check,
        })
    }
}
