//! Protected squash landing from host-verified, committed snapshots.
//! Type-check visible prefixes and run the merge gate on the combined tree.
//!
//! Every check is the host's merge check against the current tip: lint, the
//! build and the tests the change can affect since its merge base. A test
//! that also fails at the merge base does not count against a change, so a
//! broken default branch still admits its fix. The scheduled full suites on
//! the default branch catch what the selection leaves out.
use serde_json::Value;
use std::{process::Command, thread, time::Duration};

mod failure;
mod gate;
pub(crate) mod prefix;
mod pulls;
mod receipt;
mod staging;

use pulls::Pull;
use staging::Batch;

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
// Only repeat independent reads. In particular a lost write response is
// not permission to issue another merge, status or comment.
fn read(program: &str, args: &[&str]) -> Result<String, String> {
    for delay in [1, 4] {
        match cmd(program, args) {
            Err(error)
                if [
                    "error connecting to api.github.com",
                    "Could not resolve host",
                    "Failed to connect",
                    "Connection reset by peer",
                    "TLS handshake timeout",
                    "HTTP 502",
                    "HTTP 503",
                    "HTTP 504",
                ]
                .iter()
                .any(|message| error.contains(message)) =>
            {
                eprintln!("land: {error}; retrying read in {delay}s");
                thread::sleep(Duration::from_secs(delay));
            }
            result => return result,
        }
    }
    cmd(program, args)
}

fn api(path: &str) -> Result<Value, String> {
    serde_json::from_str(&read("gh", &["api", path])?).map_err(|e| e.to_string())
}

// A status or a merge can be accepted before its read endpoint catches up.
// Repeat only the observation, never the write.
fn read_after_write(path: &str, waiting: impl Fn(&Value) -> bool) -> Result<Value, String> {
    let mut value = api(path)?;
    for delay in [1, 2, 4] {
        if !waiting(&value) {
            break;
        }
        thread::sleep(Duration::from_secs(delay));
        value = api(path)?;
    }
    Ok(value)
}

fn git(args: &[&str]) -> Result<String, String> {
    cmd("git", args)
}
fn tip(branch: &str) -> Result<String, String> {
    read(
        "git",
        &[
            "ls-remote",
            "--exit-code",
            "origin",
            &format!("refs/heads/{branch}"),
        ],
    )?
    .split_whitespace()
    .next()
    .map(str::to_owned)
    .ok_or_else(|| format!("missing branch {branch}"))
}

/// The pause before the next batch after GitHub refused to merge.
const AFTER_REFUSAL: Duration = Duration::from_secs(5);

/// The repository and its default branch as GitHub has them now.
fn repository() -> Result<(String, String), String> {
    let info = read(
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
    Ok((repo.to_owned(), branch.to_owned()))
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
    let (repo, mut branch) = repository()?;
    let repo = repo.as_str();
    // Neither a dry run nor a verification merges anything.
    let _queue_lock = if dry || verify {
        None
    } else {
        Some(receipt::lock(repo)?)
    };
    let numbers = number.into_iter().collect::<Vec<_>>();
    let mut consecutive = 0;
    let mut reasons = std::collections::BTreeMap::new();
    loop {
        if !dry && !verify {
            receipt::follow(repo, &branch)?;
        }
        let mut members = pulls::list(repo, &branch, &numbers, verify, !dry && !verify)?;
        if !dry && !verify {
            // One that GitHub refuses, for whatever reason, must not keep the
            // others waiting.
            let mut refused = std::collections::BTreeMap::new();
            for p in &members {
                refused.insert(p.number, receipt::refusals(repo, p)?.any);
            }
            members.sort_by_key(|p| refused[&p.number]);
        }
        if members.is_empty() && number.is_some() {
            return Err("pull request not ready or already sent back".into());
        }
        if members.is_empty() && !once && !dry {
            // Nothing is ever ready on a branch that is no longer the default.
            let (_, now) = repository()?;
            if now != branch {
                eprintln!("land: the default branch is now {now}, no longer {branch}");
                branch = now;
                continue;
            }
        }
        // Failed checks are ordinary decisions. Infrastructure and publication
        // errors without confirmation stop the controller.
        let outcome = if members.is_empty() {
            Outcome::default()
        } else {
            batch(repo, &branch, members, dry, verify)?
        };
        if once || dry || number.is_some() {
            return if outcome.failures.is_empty() {
                Ok(())
            } else {
                Err(outcome.failures.join("\n"))
            };
        }
        if outcome.landed {
            consecutive = 0;
        }
        if let Some(reason) = outcome.refusal {
            consecutive += 1;
            *reasons.entry(reason).or_insert(0u64) += 1;
            eprintln!("landing refusals by reason: {reasons:?}");
            if outcome.set_aside {
                // The change GitHub kept refusing is out of the way.
                consecutive = 0;
            } else if consecutive >= 3 {
                return Err(format!("three consecutive refused batches: {reasons:?}"));
            } else {
                // GitHub may still be computing what our last merge changed.
                thread::sleep(AFTER_REFUSAL);
            }
        }
        for failure in outcome.failures {
            eprintln!("land: {failure}");
        }
        println!("land: cycle complete");
        if !outcome.landed && !outcome.set_aside && outcome.refusal.is_none() {
            thread::sleep(Duration::from_secs(60));
        }
    }
}

#[derive(Default)]
struct Outcome {
    landed: bool,
    /// A request was sent back although the combined tree passed, so the
    /// others are staged again at once.
    set_aside: bool,
    failures: Vec<String>,
    /// Why the batch ended before its last member landed.
    refusal: Option<&'static str>,
}

fn batch(
    repo: &str,
    branch: &str,
    members: Vec<Pull>,
    dry: bool,
    verify: bool,
) -> Result<Outcome, String> {
    let base = tip(branch)?;
    let mut fetch = vec!["fetch", "-q", "--no-tags", "origin", &base];
    fetch.extend(members.iter().map(|p| p.head.as_str()));
    read("git", &fetch)?;
    let mut accepted = vec![];
    let mut parent = base.clone();
    for p in members {
        if let Some(commit) = staging::squash(&parent, &p)? {
            parent = commit;
            accepted.push(p);
        }
    }
    if accepted.is_empty() {
        return Ok(Outcome {
            failures: vec!["no clean merge".into()],
            ..Outcome::default()
        });
    }
    println!(
        "staging {:?} on {base}",
        accepted.iter().map(|p| p.number).collect::<Vec<_>>()
    );
    if dry {
        return Ok(Outcome::default());
    }
    if !verify {
        protection(repo, branch)?;
    }
    let cycle = Cycle {
        repo,
        branch,
        base: &base,
        verify,
    };
    if verify {
        // Explicit draft verification qualifies only this submitted commit.
        let p = &accepted[0];
        let check = gate::check(repo, &p.head, &base)?;
        if check.digest.is_none() {
            let failure = failure::diagnose(
                &check.job,
                check.junit.as_deref(),
                &base,
                std::slice::from_ref(&p.head),
            )?;
            return Ok(Outcome {
                failures: vec![cycle.reject(p, &check, &failure.summary)?],
                ..Outcome::default()
            });
        }
        cycle.validate(&accepted, &[0])?;
        gate::publish(
            repo,
            &p.head,
            &check,
            &serde_json::json!([repo, branch, base, p.number, p.head, "verify"]),
        )?;
        return Ok(Outcome::default());
    }
    cycle.decide(&accepted, parent)
}

struct Cycle<'a> {
    repo: &'a str,
    branch: &'a str,
    base: &'a str,
    verify: bool,
}

impl Cycle<'_> {
    fn reject(&self, p: &Pull, check: &gate::Check, summary: &str) -> Result<String, String> {
        let message = format!("#{}: {summary}", p.number);
        if self.verify {
            return Ok(message);
        }
        if pulls::ready(self.repo, self.branch, &[p.number], false)?
            .iter()
            .any(|now| now.head == p.head)
            && tip(self.branch)? == self.base
        {
            let job = &check.job;
            send_back(
                self.repo,
                p,
                &format!(
                    "{summary} Base `{}`.\n\nReproduce with `cargo xtask reproduce {job}`.",
                    self.base
                ),
            )?;
        }
        Ok(message)
    }

    /// Whether `base` and the checked heads are still the current ones.
    fn unchanged(&self, members: &[Pull], indices: &[usize], base: &str) -> Result<bool, String> {
        let numbers: Vec<_> = indices.iter().map(|&i| members[i].number).collect();
        let current = pulls::ready(self.repo, self.branch, &numbers, self.verify)?;
        Ok(indices
            .iter()
            .all(|&i| current.iter().any(|q| q.is_still(&members[i])))
            && tip(self.branch)? == base)
    }

    /// `p` as GitHub has it now, unless it or `base` is no longer current.
    fn current(&self, p: &Pull, base: &str) -> Result<Option<Pull>, String> {
        let now = pulls::ready(self.repo, self.branch, &[p.number], self.verify)?
            .into_iter()
            .find(|q| q.is_still(p));
        Ok(if tip(self.branch)? == base { now } else { None })
    }

    /// Refuse to publish onto a base or heads other than the checked ones.
    fn validate(&self, members: &[Pull], indices: &[usize]) -> Result<(), String> {
        if self.unchanged(members, indices, self.base)? {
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

/// Say on the request why the queue leaves this head out from now on.
fn send_back(repo: &str, p: &Pull, reason: &str) -> Result<(), String> {
    let text = format!(
        "<!-- land-queue sent back {} -->\n{reason} Push a new head to requeue.",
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
    /// Try the entire staged tree first. A failed set says nothing about
    /// either half. Check the older half first, and publish at most one
    /// passing set: all remaining work must be staged on the new base.
    fn decide(&self, members: &[Pull], tip: String) -> Result<Outcome, String> {
        let mut failures = Vec::new();
        let mut pending = vec![(0..members.len(), Some(tip))];
        while let Some((range, staged)) = pending.pop() {
            let indices: Vec<_> = range.clone().collect();
            let batch = match staged {
                Some(sha) => Batch::new(self.base, members, indices, sha),
                None => {
                    // A correction can arrive during the original check or
                    // while checking the other half. Recheck this half just
                    // before spending another compile turn on it.
                    if !self.unchanged(members, &indices, self.base)? {
                        failures.push("base or ready heads changed before bisection".into());
                        break;
                    }
                    let Some(batch) = Batch::build(self.base, members, indices)? else {
                        // This half depends on changes in the omitted half.
                        // Reconsider conflicts on the next queue cycle.
                        continue;
                    };
                    batch
                }
            };
            let result = batch.check(self.repo)?;
            if result.check.digest.is_some() {
                if !self.unchanged(members, &result.batch.indices, self.base)? {
                    failures.push("base or ready heads changed during staging".into());
                    break;
                }
                return result.merge(self, members, failures);
            }

            let failure = result.diagnose(self.base)?;
            if range.len() == 1 {
                failures.push(self.reject(
                    &members[range.start],
                    &result.check,
                    &failure.summary,
                )?);
            } else {
                for suspect in failure.suspects {
                    eprintln!(
                        "land: failed tests may involve #{}",
                        members[range.start + suspect].number
                    );
                }
                failures.push(failure.summary);
                let mid = range.start + range.len().div_ceil(2);
                pending.push((mid..range.end, None));
                pending.push((range.start..mid, None));
            }
        }
        Ok(Outcome {
            failures,
            ..Outcome::default()
        })
    }
}

pub(crate) fn reproduce(project: &str, job: &Job) -> Result<(), String> {
    gate::reproduce(project, job)
}
