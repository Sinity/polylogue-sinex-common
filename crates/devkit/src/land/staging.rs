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

/// After so many refusals of one head the queue leaves it out.
const REFUSALS: i64 = 3;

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
        let super::prefix::Checks {
            verdict: prefixes,
            job,
            basis,
        } = super::prefix::check(cycle.base, &staged)?;
        let prefix_job = job.map(|job| job.to_string());
        if let Some(rejected) = prefixes.rejected {
            let p = &members[self.batch.indices[rejected.index]];
            let summary = format!(
                "Adding #{} to the staged group failed the prefix type check in job {}{}.",
                p.number,
                prefix_job.unwrap_or_default(),
                if rejected.compiler {
                    ""
                } else {
                    ": it could not be built, no compiler error"
                }
            );
            if cycle.unchanged(members, &self.batch.indices, cycle.base)? {
                let reason = format!("{summary} Base `{}`.", cycle.base);
                super::send_back(cycle.repo, p, &reason)?;
            }
            outcome.failures.push(summary);
            outcome.set_aside = true;
            return Ok(outcome);
        }
        for &index in &prefixes.unchecked {
            eprintln!(
                "land: the tree up to #{} has an unresolved failure: a prefix does not build, \
                 nor does the tree before it (job {}, base {})",
                members[self.batch.indices[index]].number,
                prefix_job.as_deref().unwrap_or_default(),
                cycle.base
            );
        }
        let unchecked: Vec<_> = prefixes.unchecked.iter().map(|&i| staged[i]).collect();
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
                "tree":tree,"staged":staged,"checked":check.commit,"combined":self.batch.sha,"prefix_job":prefix_job,
                "prefix_basis":basis[index],"prefix_checked":!unchecked.contains(&basis[index])});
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
            let mut mergeable = false;
            let reply = (|| {
                gate::publish(cycle.repo, &p.head, check, &scope)?;
                protection(cycle.repo, cycle.branch)?;
                let Some(now) = cycle.current(p, &parent)? else {
                    return Err("base or ready heads changed after status".into());
                };
                mergeable = now.mergeable;
                squash_merge(cycle, p, &subject)
            })();
            let sha = match attempt.observe(reply, mergeable, cycle.branch)? {
                Ok(sha) => sha,
                Err(reason) => {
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
                    if receipt::refusals(cycle.repo, p)?.of_change >= REFUSALS {
                        let answer = reason
                            .rsplit_once("gh: ")
                            .map_or(&*reason, |(_, said)| said);
                        let said = format!(
                            "GitHub refused to merge this change {REFUSALS} times, last with `{answer}`."
                        );
                        super::send_back(cycle.repo, p, &said)?;
                        outcome.set_aside = true;
                    }
                    outcome.failures.push(reason);
                    return Ok(outcome);
                }
            };
            parent = sha;
            outcome.landed = true;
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
