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
    checked_head: bool,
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
        // Only a current single PR can use the native squash endpoint.
        // Checking a stale head first would test a tree we cannot land.
        let checked_head = self.heads.len() == 1
            && git(&["rev-parse", &format!("{}^{{tree}}", self.heads[0])])?
                == git(&["rev-parse", &format!("{}^{{tree}}", self.sha)])?;
        let commit = if checked_head {
            &self.heads[0]
        } else {
            &self.sha
        };
        let check = gate::check(repo, commit, &self.base)?;
        Ok(CheckedBatch {
            batch: self,
            check,
            checked_head,
        })
    }
}

impl CheckedBatch {
    pub fn merge(&self, cycle: &Cycle<'_>, members: &[Pull]) -> Result<(), String> {
        let repo = cycle.repo;
        let branch = cycle.branch;
        let indices = &self.batch.indices;
        protection(repo, branch)?;
        if self.checked_head {
            // The protected PR endpoint compares the exact submitted SHA and
            // marks the PR merged. There is just one branch update.
            let p = &members[indices[0]];
            gate::publish(repo, &p.head, &self.check)?;
            cycle.validate(members, indices)?;
            let response = cmd(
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
            )
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()));
            let sha = match response {
                Ok(reply) if reply["merged"] == true && reply["sha"].is_string() => {
                    reply["sha"].as_str().expect("string SHA").to_owned()
                }
                Ok(reply) if reply["merged"] == false => {
                    return Err(format!("merge refused for #{}", p.number));
                }
                other => {
                    let pr = api(&format!("repos/{repo}/pulls/{}", p.number))?;
                    let error = other
                        .err()
                        .unwrap_or_else(|| format!("unconfirmed merge of #{}", p.number));
                    if pr["merged"] != true
                        || pr["head"]["sha"] != p.head
                        || pr["base"]["ref"] != branch
                    {
                        return Err(error);
                    }
                    let sha = pr["merge_commit_sha"].as_str().ok_or("missing merge SHA")?;
                    if tip(branch)? != sha {
                        return Err(error);
                    }
                    sha.to_owned()
                }
            };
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
            let update = git(&[
                "push",
                "--atomic",
                "origin",
                &format!("{sha}:{target}"),
                &format!(":{temporary}"),
            ]);
            // The remote may have committed the atomic update before the
            // transport failed. Only its exact checked tip proves success.
            if tip(branch)? != *sha {
                return Err(update.err().unwrap_or_else(|| {
                    format!("could not confirm {branch} at {sha} after atomic push")
                }));
            }
            Ok::<_, String>(())
        })();
        if let Err(error) = publish {
            // An interrupted push may have reached the server. Never retry
            // the branch update. Remove only our own unchanged staging ref.
            let refs = super::read("git", &["ls-remote", "origin", &temporary])?;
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
            if pr["state"] == "open"
                && let Err(error) = cmd(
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
                )
            {
                let current = api(&format!("repos/{repo}/pulls/{}", p.number))?;
                if current["state"] != "closed" || current["head"]["sha"] != p.head {
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}
