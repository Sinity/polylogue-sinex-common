//! Protected squash landing from host-verified, committed snapshots.
//! Only a green combined tree may be merged, in its original order.
use serde_json::Value;
use std::{fs::File, process::Command, thread, time::Duration};

mod failure;
mod gate;
mod pulls;
mod staging;
#[cfg(test)]
mod tests;

use pulls::Pull;
use staging::{CheckedProposal, Proposal};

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
        let result = pulls::ready(repo, branch, &numbers, verify).and_then(|members| {
            if members.is_empty() && number.is_some() {
                return Err("pull request not ready or already sent back".into());
            }

            if members.is_empty() {
                return Ok(());
            }
            batch(repo, branch, members, dry, verify)
        });
        match &result {
            Ok(()) => println!("land: cycle complete"),
            Err(e) => eprintln!("land: cycle failed: {e}"),
        }
        if once || dry || number.is_some() {
            drop(queue_lock);
            return result;
        }
        thread::sleep(Duration::from_secs(60))
    }
}

fn prefixes(len: usize) -> Vec<Vec<usize>> {
    let mut lengths = vec![1, len.div_ceil(2), len];
    lengths.dedup();
    lengths.into_iter().map(|n| (0..n).collect()).collect()
}

// Check suspects separately before blaming any change for a failed test.
fn isolation(len: usize, suspects: &[usize]) -> Vec<Vec<usize>> {
    let mut rest = vec![];
    let mut groups = vec![];
    for index in 0..len {
        if suspects.is_empty() || suspects.contains(&index) {
            groups.push(vec![index])
        } else {
            rest.push(index)
        }
    }
    if !rest.is_empty() {
        groups.push(rest)
    }
    groups
}

// Evidence can overlap. Never let a speculative red prefix veto a
// successful full proposal, or join two independent green trees.
fn disposition<'a>(
    n: usize,
    checks: impl Iterator<Item = (&'a [usize], bool)>,
) -> (Vec<usize>, Option<&'a [usize]>) {
    let checks: Vec<_> = checks.collect();
    if let Some(&(full, _)) = checks
        .iter()
        .find(|(group, green)| *green && group.len() == n)
    {
        return (vec![], Some(full));
    }
    let rejected: Vec<_> = checks
        .iter()
        .filter(|(group, green)| !green && group.len() == 1)
        .map(|(g, _)| g[0])
        .collect();
    let best = checks
        .into_iter()
        .filter(|(group, green)| *green && group.iter().all(|i| !rejected.contains(i)))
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
) -> Result<(), String> {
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
        return Err("no clean merge".into());
    }
    println!(
        "staging {:?} on {base}",
        accepted.iter().map(|p| p.number).collect::<Vec<_>>()
    );
    if dry {
        return Ok(());
    }
    if !verify {
        protection(repo, branch)?;
    }
    // The required status belongs to the actual PR commit. Never transfer
    // a green combined result to a head that has not passed on its own.
    let results = thread::scope(|scope| {
        let checks: Vec<_> = accepted
            .iter()
            .map(|p| scope.spawn(move || gate::check(repo, &p.head)))
            .collect();
        checks
            .into_iter()
            .map(|c| c.join().expect("head check"))
            .collect::<Vec<_>>()
    });
    let mut members = vec![];
    let mut proofs = vec![];
    let mut errors = vec![];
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
                if !verify {
                    send_back(repo, &p, &base, &check.job, &failure.summary)?
                }
                errors.push(format!("#{}: {}", p.number, failure.summary));
            }
            Err(e) => errors.push(format!("#{}: {e}", p.number)),
        }
    }
    if !members.is_empty() {
        decide(repo, branch, &base, &members, &proofs, verify)?
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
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

fn round(
    repo: &str,
    base: &str,
    members: &[Pull],
    proofs: &[gate::Check],
    groups: Vec<Vec<usize>>,
    checked: &mut Vec<CheckedProposal>,
) -> Result<(), String> {
    let mut pending = vec![];
    for group in groups {
        if checked.iter().any(|r| r.proposal.group == group) {
            continue;
        }
        if let Some(proposal) = Proposal::build(base, members, group)? {
            pending.push(proposal)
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
    let mut failures = vec![];
    for result in results {
        match result {
            Ok(r) => checked.push(r),
            Err(e) => failures.push(e),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

fn decide(
    repo: &str,
    branch: &str,
    base: &str,
    members: &[Pull],
    proofs: &[gate::Check],
    verify: bool,
) -> Result<(), String> {
    let n = members.len();
    let mut checked = vec![];
    round(repo, base, members, proofs, prefixes(n), &mut checked)?;
    let full = checked.last().ok_or("no staging result")?;
    if full.proposal.group.len() != n {
        return Err("combined proposal unavailable".into());
    }
    let red = full.check.digest.is_none();
    if red && n > 1 {
        let diagnosis = full.diagnose(base)?;
        println!("{}", diagnosis.summary);
        round(
            repo,
            base,
            members,
            proofs,
            isolation(n, &diagnosis.suspects),
            &mut checked,
        )?;
    }
    let numbers: Vec<_> = members.iter().map(|p| p.number).collect();
    let current = pulls::ready(repo, branch, &numbers, verify)?;
    if tip(branch)? != base
        || !members.iter().all(|p| {
            current
                .iter()
                .any(|q| q.number == p.number && p.head == q.head)
        })
    {
        return Err("base or ready heads changed during staging".into());
    }
    let (rejected, best) = disposition(
        n,
        checked
            .iter()
            .map(|r| (r.proposal.group.as_slice(), r.check.digest.is_some())),
    );
    for i in &rejected {
        let r = checked
            .iter()
            .find(|r| r.proposal.group == [*i])
            .expect("red single");
        let failure = r.diagnose(base)?;
        if !verify {
            send_back(repo, &members[*i], base, &r.check.job, &failure.summary)?
        }
        eprintln!("{}", failure.summary);
    }
    if let Some(group) = best {
        for &i in group {
            gate::publish(repo, &members[i].head, &proofs[i])?
        }
        if !verify {
            protection(repo, branch)?;
            checked
                .iter()
                .find(|r| r.proposal.group == group)
                .expect("selected proposal")
                .proposal
                .merge(repo, branch, base, members)?;
        }
    }
    if red {
        Err(format!(
            "combined check failed; {} isolated failures",
            rejected.len()
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn reproduce(project: &str, job: &Job) -> Result<(), String> {
    gate::reproduce(project, job)
}
