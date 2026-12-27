//! Build a deterministic local sequence of squashes to check, then merge its
//! pull requests through GitHub in the same order.
use super::{AUTHOR, Cycle, Pull, cmd, failure, gate, git, output, protection, receipt};
use serde_json::{Value, json};
use std::process::Command;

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
            &format!("{} (#{})\n\nSource head: {}", p.title, p.number, p.head),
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
    pub fn merge(
        &self,
        cycle: &Cycle<'_>,
        members: &[Pull],
        failures: Vec<String>,
    ) -> Result<super::Outcome, String> {
        let mut outcome = super::Outcome {
            failures,
            ..Default::default()
        };
        protection(cycle.repo, cycle.branch)?;
        let range = format!("{}..{}", self.batch.base, self.batch.sha);
        let staged = git(&["rev-list", "--reverse", &range])?;
        let staged: Vec<_> = staged.lines().collect();
        if staged.len() != self.batch.indices.len() {
            return Err(format!("{range} does not hold one squash per member"));
        }
        let prefix_job = match super::prefix::check(cycle.base, &staged)? {
            super::prefix::Check::Passed(job) => job.map(|j| j.to_string()),
            super::prefix::Check::Failed(index, job) => {
                let i = self.batch.indices[index];
                let p = &members[i];
                let summary = format!(
                    "Adding #{} to the staged group failed the prefix type check in job {job}.",
                    p.number
                );
                if cycle.unchanged(members, &self.batch.indices, cycle.base)? {
                    let text = format!(
                        "<!-- land-queue sent back {} -->\n{summary} Base `{}`. Push a new head to requeue.",
                        p.head, cycle.base
                    );
                    cmd(
                        "gh",
                        &[
                            "pr",
                            "comment",
                            &p.number.to_string(),
                            "-R",
                            cycle.repo,
                            "--body",
                            &text,
                        ],
                    )?;
                }
                outcome.failures.push(summary);
                outcome.advanced = true;
                return Ok(outcome);
            }
        };
        let check = &self.check;
        let mut parent = self.batch.base.clone();
        let order: Vec<_> = self
            .batch
            .indices
            .iter()
            .map(|&i| json!({"number":members[i].number,"head":members[i].head}))
            .collect();
        for (index, (&i, staged)) in self.batch.indices.iter().zip(staged).enumerate() {
            let p = &members[i];
            let tree = git(&["rev-parse", &format!("{staged}^{{tree}}")])?;
            let scope = json!({"repo":cycle.repo,"branch":cycle.branch,"base":cycle.base,
                "order":order,"position":index,"number":p.number,"head":p.head,"parent":parent,
                "tree":tree,"staged":staged,"checked":check.commit,"combined":self.batch.sha,"prefix_job":prefix_job});
            let subject = format!("{} (#{})", p.title, p.number);
            let intent = json!({"scope":scope,"subject":subject,"title":p.title,
                "sources":receipt::sources(cycle.base,p)?,"job":check.job.to_string(),
                "controller_job":std::env::var("AGENTCTL_JOB_ID").ok(),
                "attempt":check.attempt,"digest":check.digest});
            if !cycle.unchanged(members, &[i], &parent)? {
                eprintln!(
                    "land: #{} or {} changed before merging",
                    p.number, cycle.branch
                );
                return Ok(outcome);
            }
            let attempt = receipt::Attempt::begin(cycle.repo, cycle.branch, p, intent)?;
            let reply = (|| {
                gate::publish(cycle.repo, &p.head, check, &scope)?;
                protection(cycle.repo, cycle.branch)?;
                if !cycle.unchanged(members, &[i], &parent)? {
                    return Err("base or ready heads changed after status".into());
                }
                squash_merge(cycle, p, &subject)
            })();
            let error = reply.as_ref().err().cloned();
            let Some(sha) = attempt.observe(reply, cycle.branch)? else {
                let reason = error.ok_or("unconfirmed landing")?;
                outcome.refusal = Some(if reason.contains("Base branch was modified") {
                    "base modified"
                } else if reason.contains("not mergeable") {
                    "mergeability"
                } else if reason.contains("HTTP 405") {
                    "other 405"
                } else if reason.contains("HTTP 409") {
                    "head conflict"
                } else {
                    "unconfirmed or changed inputs"
                });
                outcome.failures.push(reason);
                return Ok(outcome);
            };
            parent = sha;
            outcome.advanced = true;
            println!("merged #{} at {parent}, verified tree {tree}", p.number);
        }
        Ok(outcome)
    }
}

// Even a definite refusal ends this cycle. Re-read the live base and
// remaining requests before making another decision.
fn squash_merge(cycle: &Cycle<'_>, p: &Pull, subject: &str) -> Result<String, String> {
    let path = format!("repos/{}/pulls/{}/merge", cycle.repo, p.number);
    let response = cmd(
        "gh",
        &[
            "api",
            "--method",
            "PUT",
            &path,
            "-f",
            "merge_method=squash",
            "-f",
            &format!("sha={}", p.head),
            "-f",
            &format!("commit_title={subject}"),
        ],
    )?;
    let reply: Value = serde_json::from_str(&response).map_err(|e| e.to_string())?;
    match (reply["merged"].as_bool(), reply["sha"].as_str()) {
        (Some(true), Some(sha)) => Ok(sha.to_owned()),
        (Some(false), _) => Err(format!("merge refused for #{}", p.number)),
        _ => Err(format!("unconfirmed merge of #{}", p.number)),
    }
}
