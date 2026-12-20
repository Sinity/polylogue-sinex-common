//! Build a deterministic sequence of squashes. Publish its tip in one update.
use super::{AUTHOR, Cycle, Pull, api, cmd, failure, gate, git, output, protection, tip};
use serde_json::Value;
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
    pub fn build(
        base: &str,
        members: &[Pull],
        indices: Vec<usize>,
    ) -> Result<Option<Self>, String> {
        let mut sha = base.to_owned();
        let mut heads = vec![];
        for &i in &indices {
            let Some(next) = squash(&sha, &members[i])? else {
                return Ok(None);
            };
            sha = next;
            heads.push(members[i].head.clone());
        }
        Ok(Some(Self {
            indices,
            base: base.to_owned(),
            sha,
            heads,
        }))
    }

    pub fn check(self, repo: &str, proofs: &[gate::Check]) -> Result<CheckedBatch, String> {
        // A verified head check can also prove the batch when its tree
        // is unchanged. It cannot authorize another head's status.
        let tree = git(&["rev-parse", &format!("{}^{{tree}}", self.sha)])?;
        let check = if self.heads.len() == 1
            && git(&["rev-parse", &format!("{}^{{tree}}", self.heads[0])])? == tree
        {
            proofs[self.indices[0]].clone()
        } else {
            gate::check(repo, &self.sha, &self.base)?
        };
        Ok(CheckedBatch { batch: self, check })
    }
}

impl CheckedBatch {
    pub fn merge(&self, cycle: &Cycle<'_>, members: &[Pull]) -> Result<(), String> {
        let repo = cycle.repo;
        let branch = cycle.branch;
        let indices = &self.batch.indices;
        protection(repo, branch)?;
        if let [i] = indices[..] {
            // The protected PR endpoint compares the exact submitted SHA and
            // marks the PR merged. There is just one branch update.
            let p = &members[i];
            cycle.validate(members, indices)?;
            let reply: Value = serde_json::from_str(&cmd(
                "gh",
                &[
                    "api",
                    "--method",
                    "PUT",
                    &format!("repos/{repo}/pulls/{}/merge", p.number),
                    "-f",
                    "merge_method=squash",
                    "-f",
                    &format!("sha={}", p.head),
                ],
            )?)
            .map_err(|e| e.to_string())?;
            if reply["merged"] != true {
                return Err(format!("merge refused for #{}", p.number));
            }
            let sha = reply["sha"].as_str().ok_or("missing merge SHA")?;
            let landed = api(&format!("repos/{repo}/git/commits/{sha}"))?;
            let tree = git(&["rev-parse", &format!("{}^{{tree}}", self.batch.sha)])?;
            if landed["tree"]["sha"] != tree {
                return Err(format!(
                    "{branch} after #{} differs from the tested tree",
                    p.number
                ));
            }
            println!("merged #{} at {sha}, verified tree {tree}", p.number);
            return Ok(());
        }

        // GitHub needs the commit object before it can accept a status.
        // Only the final, signed commit can advance the protected branch.
        let sha = &self.batch.sha;
        let temporary = format!("refs/heads/land-checked-{sha}");
        let target = format!("refs/heads/{branch}");
        git(&["push", "--quiet", "origin", &format!("{sha}:{temporary}")])?;
        let publish = (|| {
            gate::publish(repo, sha, &self.check)?;
            cycle.validate(members, indices)?;
            git(&[
                "push",
                "--atomic",
                "origin",
                &format!("{sha}:{target}"),
                &format!(":{temporary}"),
            ])?;
            Ok::<_, String>(())
        })();
        if let Err(error) = publish {
            // An interrupted push may have reached the server. Never retry
            // the branch update. Remove only our own unchanged staging ref.
            let refs = git(&["ls-remote", "origin", &temporary])?;
            if refs.split_whitespace().next() == Some(sha) {
                git(&[
                    "push",
                    &format!("--force-with-lease={temporary}:{sha}"),
                    "origin",
                    &format!(":{temporary}"),
                ])
                .map_err(|cleanup| format!("{error}; staging cleanup failed: {cleanup}"))?;
            }
            return Err(error);
        }
        if tip(branch)? != *sha {
            return Err(format!(
                "could not confirm {branch} at {sha} after atomic push"
            ));
        }
        println!("advanced {branch} to the tested commit {sha}");
        // Linear squashes do not contain the original heads as parents.
        // Close the corresponding requests only after the atomic update.
        for &i in indices {
            let p = &members[i];
            let pr = api(&format!("repos/{repo}/pulls/{}", p.number))?;
            if pr["head"]["sha"] != p.head {
                return Err(format!(
                    "#{} changed after landing {} at {sha}",
                    p.number, p.head
                ));
            }
            if pr["state"] == "open" {
                cmd(
                    "gh",
                    &[
                        "pr",
                        "close",
                        &p.number.to_string(),
                        "-R",
                        repo,
                        "--comment",
                        &format!("Landed `{}` in the checked batch at {sha}.", p.head),
                    ],
                )?;
            }
        }
        Ok(())
    }
}
