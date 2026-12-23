//! Protected squash landing from host-verified, committed snapshots.
//! Each batch advances the protected branch once, to a checked tree.
//!
//! Every check is the host's merge check against the current tip: lint, the
//! build and the tests the change can affect since its merge base. A test
//! that also fails at the merge base does not count against a change, so a
//! broken default branch still admits its fix. The scheduled full suites on
//! the default branch catch what the selection leaves out.
use serde_json::Value;
use std::{fs::File, process::Command, thread, time::Duration};

mod failure;
mod gate;
mod pulls;
mod staging;
#[cfg(test)]
mod tests;

use pulls::Pull;
use staging::{Batch, CheckedBatch};

/// A task number can be reused. Pair it with its original AgentCTL job ID
/// in every lookup, including the command in a failure comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    task: u64,
    id: String,
}

impl Job {
    fn new(task: u64, id: &str) -> Result<Self, String> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("invalid AgentCTL job ID".into());
        }
        Ok(Self {
            task,
            id: id.into(),
        })
    }
}

impl std::str::FromStr for Job {
    type Err = String;

    fn from_str(reference: &str) -> Result<Self, String> {
        let (task, id) = reference
            .split_once('/')
            .ok_or("expected TASK_NUMBER/JOB_ID")?;
        Self::new(
            task.parse()
                .map_err(|error| format!("invalid task number: {error}"))?,
            id,
        )
    }
}

impl std::fmt::Display for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.task, self.id)
    }
}

const AUTHOR: &str = "landing-queue@users.noreply.github.com";

fn output(command: &mut Command) -> Result<String, String> {
    let result = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !result.status.success() {
        return Err(format!(
            "{} {}: {}",
            command.get_program().to_string_lossy(),
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    String::from_utf8(result.stdout).map_err(|e| e.to_string())
}
fn cmd(program: &str, args: &[&str]) -> Result<String, String> {
    output(Command::new(program).args(args)).map(|s| s.trim().to_string())
}
fn api(path: &str) -> Result<Value, String> {
    serde_json::from_str(&cmd("gh", &["api", path])?).map_err(|e| e.to_string())
}
fn git(args: &[&str]) -> Result<String, String> {
    cmd("git", args)
}
fn tip(branch: &str) -> Result<String, String> {
    git(&[
        "ls-remote",
        "--exit-code",
        "origin",
        &format!("refs/heads/{branch}"),
    ])?
    .split_whitespace()
    .next()
    .map(str::to_owned)
    .ok_or_else(|| format!("missing branch {branch}"))
}

/// Run in the repository root. Verification can qualify a draft but never merge it.
pub fn run(args: &[String]) -> Result<(), String> {
    let usage =
        "usage: cargo xtask land [--dry-run | --verify] NUMBER | --queue [--once] [--dry-run]";
    let (mut number, mut queue, mut once, mut dry, mut verify) = (None, false, false, false, false);
    for arg in args {
        match arg.as_str() {
            "--queue" => queue = true,
            "--once" => once = true,
            "--dry-run" => dry = true,
            "--verify" => verify = true,
            _ if number.is_none() => {
                number = Some(arg.parse::<u64>().ok().filter(|n| *n > 0).ok_or(usage)?)
            }
            _ => return Err(usage.into()),
        }
    }
    if queue == number.is_some() || (verify && (queue || dry)) || (!queue && once) {
        return Err(usage.into());
    }
    let info = cmd(
        "gh",
        &[
            "repo",
            "view",
            "--json",
            "nameWithOwner,defaultBranchRef",
            "--jq",
            "[.nameWithOwner,.defaultBranchRef.name]|@tsv",
        ],
    )?;
    let (repo, branch) = info.split_once('\t').ok_or("missing default branch")?;
    let queue_lock = if dry || verify {
        None
    } else {
        let dir = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let file = File::open(&dir).map_err(|e| e.to_string())?;
        file.try_lock()
            .map_err(|e| format!("landing queue lock for {dir}: {e}"))?;
        Some(file)
    };
    let numbers = number.into_iter().collect::<Vec<_>>();
    loop {
        let members = pulls::ready(repo, branch, &numbers, verify)?;
        if members.is_empty() && number.is_some() {
            return Err("pull request not ready or already sent back".into());
        }
        // Failed checks are ordinary decisions. Infrastructure and publication
        // errors stop the controller, including a lost reply after a push.
        let failures = if members.is_empty() {
            Vec::new()
        } else {
            batch(repo, branch, members, dry, verify)?
        };
        if once || dry || number.is_some() {
            drop(queue_lock);
            return if failures.is_empty() {
                Ok(())
            } else {
                Err(failures.join("\n"))
            };
        }
        for failure in failures {
            eprintln!("land: {failure}");
        }
        println!("land: cycle complete");
        thread::sleep(Duration::from_secs(60))
    }
}

// Check suspects separately before blaming any change for a failed test.
fn isolation(len: usize, suspects: &[usize]) -> Vec<Vec<usize>> {
    let mut rest = vec![];
    let mut sets = vec![];
    for index in 0..len {
        if suspects.is_empty() || suspects.contains(&index) {
            sets.push(vec![index])
        } else {
            rest.push(index)
        }
    }
    if !rest.is_empty() {
        sets.push(rest)
    }
    sets
}

// A failed single cannot be rescued by an unrelated change. Never join
// independently passing sets into a tree that was not checked.
fn disposition<'a>(
    checks: impl Iterator<Item = (&'a [usize], bool)>,
) -> (Vec<usize>, Option<&'a [usize]>) {
    let checks: Vec<_> = checks.collect();
    let rejected: Vec<_> = checks
        .iter()
        .filter(|(indices, green)| !green && indices.len() == 1)
        .map(|(g, _)| g[0])
        .collect();
    let best = checks
        .into_iter()
        .filter(|(indices, green)| *green && indices.iter().all(|i| !rejected.contains(i)))
        .map(|(g, _)| g)
        .max_by_key(|g| (g.len(), std::cmp::Reverse(*g)));
    (rejected, best)
}

fn batch(
    repo: &str,
    branch: &str,
    members: Vec<Pull>,
    dry: bool,
    verify: bool,
) -> Result<Vec<String>, String> {
    let base = tip(branch)?;
    let mut fetch = vec!["fetch", "-q", "--no-tags", "origin", &base];
    fetch.extend(members.iter().map(|p| p.head.as_str()));
    git(&fetch)?;
    let mut accepted = vec![];
    let mut parent = base.clone();
    for p in members {
        match staging::squash(&parent, &p)? {
            None => eprintln!("left out #{} (conflict): {}", p.number, p.title),
            Some(commit) => {
                parent = commit;
                accepted.push(p)
            }
        }
    }
    if accepted.is_empty() {
        return Ok(vec!["no clean merge".into()]);
    }
    println!(
        "staging {:?} on {base}",
        accepted.iter().map(|p| p.number).collect::<Vec<_>>()
    );
    if dry {
        return Ok(Vec::new());
    }
    if !verify {
        protection(repo, branch)?;
    }
    // The required status belongs to the actual PR commit. Never transfer
    // a green combined result to a head that has not passed on its own.
    let results = thread::scope(|scope| {
        let base = base.as_str();
        let checks: Vec<_> = accepted
            .iter()
            .map(|p| scope.spawn(move || gate::check(repo, &p.head, base)))
            .collect();
        checks
            .into_iter()
            .map(|c| c.join().expect("head check"))
            .collect::<Vec<_>>()
    });
    let mut members = vec![];
    let mut proofs = vec![];
    let mut failures = vec![];
    let mut errors = Vec::new();
    let mut cycle = Cycle {
        repo,
        branch,
        base: &base,
        verify,
    };
    for (p, result) in accepted.into_iter().zip(results) {
        match result {
            Ok(check) if check.digest.is_some() => {
                members.push(p);
                proofs.push(check)
            }
            Ok(check) => {
                let failure = failure::diagnose(
                    &check.job,
                    check.junit.as_deref(),
                    &base,
                    std::slice::from_ref(&p.head),
                )?;
                match cycle.reject(&p, &check, &failure.summary) {
                    Ok(message) => failures.push(message),
                    Err(error) => errors.push(error),
                }
            }
            Err(e) => errors.push(format!("#{}: {e}", p.number)),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    if !members.is_empty() {
        cycle.decide(&members, &proofs, &mut failures)?;
    }
    Ok(failures)
}

struct Cycle<'a> {
    repo: &'a str,
    branch: &'a str,
    base: &'a str,
    verify: bool,
}

impl Cycle<'_> {
    fn reject(&mut self, p: &Pull, check: &gate::Check, summary: &str) -> Result<String, String> {
        let message = format!("#{}: {summary}", p.number);
        if self.verify {
            return Ok(message);
        }
        if pulls::ready(self.repo, self.branch, &[p.number], false)?
            .iter()
            .any(|now| now.head == p.head)
            && tip(self.branch)? == self.base
        {
            send_back(self.repo, p, self.base, &check.job, summary)?;
        }
        Ok(message)
    }

    /// Whether the checked base and heads are still the current ones.
    fn unchanged(&self, members: &[Pull], indices: &[usize]) -> Result<bool, String> {
        let numbers: Vec<_> = indices.iter().map(|&i| members[i].number).collect();
        let current = pulls::ready(self.repo, self.branch, &numbers, self.verify)?;
        Ok(indices.iter().all(|&i| {
            current
                .iter()
                .any(|q| q.number == members[i].number && q.head == members[i].head)
        }) && tip(self.branch)? == self.base)
    }

    /// Refuse to publish onto a base or heads other than the checked ones.
    fn validate(&self, members: &[Pull], indices: &[usize]) -> Result<(), String> {
        if self.unchanged(members, indices)? {
            Ok(())
        } else {
            Err("base or ready heads changed during staging".into())
        }
    }
}

fn protection(repo: &str, branch: &str) -> Result<(), String> {
    let rules = api(&format!(
        "repos/{repo}/branches/{branch}/protection/required_status_checks"
    ))?;
    if !rules["contexts"]
        .as_array()
        .is_some_and(|names| names.iter().any(|s| s == gate::CONTEXT))
    {
        return Err(format!("{} is not required on {branch}", gate::CONTEXT));
    }
    Ok(())
}

fn send_back(repo: &str, p: &Pull, base: &str, job: &Job, summary: &str) -> Result<(), String> {
    let text = format!(
        "<!-- land-queue sent back {} -->\n{summary} Base `{base}`.\n\nReproduce with `cargo xtask reproduce {job}`. Push a new head to requeue.",
        p.head
    );
    cmd(
        "gh",
        &[
            "pr",
            "comment",
            &p.number.to_string(),
            "-R",
            repo,
            "--body",
            &text,
        ],
    )?;
    Ok(())
}

impl Cycle<'_> {
    fn check_sets(
        &mut self,
        members: &[Pull],
        proofs: &[gate::Check],
        sets: Vec<Vec<usize>>,
        checked: &mut Vec<CheckedBatch>,
        failures: &mut Vec<String>,
    ) -> Result<(), String> {
        let repo = self.repo;
        let base = self.base;
        let mut pending = vec![];
        for indices in sets {
            if checked.iter().any(|r| r.batch.indices == indices) {
                continue;
            }
            if let Some(batch) = Batch::build(base, members, indices)? {
                pending.push(batch)
            }
        }
        let results = thread::scope(|s| {
            let jobs: Vec<_> = pending
                .into_iter()
                .map(|p| s.spawn(move || p.check(repo, proofs)))
                .collect();
            jobs.into_iter()
                .map(|job| job.join().expect("staging worker"))
                .collect::<Vec<_>>()
        });
        let mut errors = Vec::new();
        for result in results {
            match result {
                Ok(r) => {
                    if r.check.digest.is_none()
                        && let [i] = r.batch.indices[..]
                    {
                        let failure = r.diagnose(base)?;
                        match self.reject(&members[i], &r.check, &failure.summary) {
                            Ok(message) => failures.push(message),
                            Err(e) => errors.push(e),
                        }
                    }
                    checked.push(r);
                }
                Err(e) => errors.push(e),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    fn decide(
        &mut self,
        members: &[Pull],
        proofs: &[gate::Check],
        failures: &mut Vec<String>,
    ) -> Result<(), String> {
        let n = members.len();
        let mut checked = vec![];
        self.check_sets(
            members,
            proofs,
            vec![(0..n).collect()],
            &mut checked,
            failures,
        )?;
        let full = checked.last().ok_or("no staging result")?;
        if full.batch.indices.len() != n {
            return Err("combined staging commit unavailable".into());
        }
        if n > 1
            && (full.check.digest.is_none()
                || checked
                    .iter()
                    .any(|r| r.batch.indices.len() == 1 && r.check.digest.is_none()))
        {
            let diagnosis = if full.check.digest.is_none() {
                let failure = full.diagnose(self.base)?;
                failures.push(failure.summary);
                failure.suspects
            } else {
                checked
                    .iter()
                    .filter(|r| r.check.digest.is_none() && r.batch.indices.len() == 1)
                    .map(|r| r.batch.indices[0])
                    .collect()
            };
            self.check_sets(
                members,
                proofs,
                isolation(n, &diagnosis),
                &mut checked,
                failures,
            )?;
        }
        let (_, best) = disposition(
            checked
                .iter()
                .map(|r| (r.batch.indices.as_slice(), r.check.digest.is_some())),
        );
        if let Some(indices) = best {
            // Someone pushed during the check. Nothing is published yet, so
            // the next cycle starts over from the new commits.
            if !self.unchanged(members, indices)? {
                failures.push("base or ready heads changed during staging".into());
                return Ok(());
            }
            for &i in indices {
                gate::publish(self.repo, &members[i].head, &proofs[i])?
            }
            if !self.verify {
                let selected = checked
                    .iter()
                    .find(|r| r.batch.indices == indices)
                    .ok_or("missing selected check")?;
                selected.merge(self, members)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn reproduce(project: &str, job: &Job) -> Result<(), String> {
    gate::reproduce(project, job)
}
