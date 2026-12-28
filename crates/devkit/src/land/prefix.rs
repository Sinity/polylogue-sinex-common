//! Type-check distinct intermediate builds in one verification slot. The signed gate
//! covers the combined tree. No status is posted until both have finished.
use super::{Job, output};
use crate::{run::RESULT_ENV, select::Workspace};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};

mod inputs;

/// What the job found, by position in the batch. It writes this for the
/// controller when it has decided. A job that ends without it was interrupted.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Verdict {
    /// Prefixes that do not build, on a tree that does not build either. That
    /// says nothing against the change each adds.
    pub unchecked: Vec<usize>,
    /// The first prefix that failed twice although the tree before it builds.
    pub rejected: Option<Rejected>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Rejected {
    pub index: usize,
    /// Whether the compiler reported errors. A build script can fail, or the
    /// manifest and lock file disagree, without one.
    pub compiler: bool,
}

impl Verdict {
    fn write(&self, path: &Path) -> Result<(), String> {
        let rejected = self
            .rejected
            .as_ref()
            .map(|r| json!({"index": r.index, "compiler": r.compiler}));
        let verdict = json!({"unchecked": self.unchecked, "rejected": rejected});
        std::fs::write(path, verdict.to_string()).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn read(path: &Path, prefixes: usize) -> Option<Self> {
        let verdict: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let position = |value: &Value| {
            let index = usize::try_from(value.as_u64()?).ok()?;
            (index < prefixes).then_some(index)
        };
        let rejected = match &verdict["rejected"] {
            Value::Null => None,
            found => Some(Rejected {
                index: position(&found["index"])?,
                compiler: found["compiler"].as_bool()?,
            }),
        };
        Some(Self {
            unchecked: verdict["unchecked"]
                .as_array()?
                .iter()
                .map(position)
                .collect::<Option<_>>()?,
            rejected,
        })
    }
}

pub(super) struct Checks<'a> {
    pub verdict: Verdict,
    pub job: Option<Job>,
    pub basis: Vec<&'a str>,
}

pub(super) fn check<'a>(base: &'a str, staged: &[&'a str]) -> Result<Checks<'a>, String> {
    let source = env::current_dir().map_err(|e| e.to_string())?;
    let basis = inputs::coverage(&source, base, staged)?;
    // Preserve original positions for failure attribution, even across a
    // skipped member. Don't allocate a verification slot for an empty plan.
    let last = staged
        .iter()
        .zip(&basis)
        .take(staged.len() - 1)
        .rposition(|(sha, input)| sha == input);
    let Some(last) = last else {
        return Ok(Checks {
            verdict: Verdict::default(),
            job: None,
            basis,
        });
    };
    let prefixes = &staged[..=last];
    // Use the controller checkout's managed target, independent of which
    // verification slot runs this job. Its lifecycle follows that checkout.
    let target =
        env::var_os("CARGO_TARGET_DIR").map_or_else(|| source.join("target"), |p| source.join(p));
    // A name of its own, so a job left over from a killed controller cannot
    // answer for this one.
    let directory = target.join("prefixes");
    std::fs::create_dir_all(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let verdict = tempfile::NamedTempFile::new_in(&directory).map_err(|e| e.to_string())?;
    let executable = env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new("agentctl");
    command
        .args(["job", "start", "--project"])
        .arg(&source)
        .args(["--snapshot", "--wait", "--json", "exec", "--"])
        .arg(executable)
        .args(["land", "--prefixes"])
        .arg(&source)
        .arg(target)
        .arg(verdict.path())
        .arg(base)
        .args(prefixes);
    for attempt in 0..2 {
        let response = command.output().map_err(|e| e.to_string())?;
        let report: Value = serde_json::from_slice(&response.stdout).map_err(|e| {
            format!(
                "no prefix job result: {e}: {}",
                String::from_utf8_lossy(&response.stderr)
            )
        })?;
        let job = Job::new(
            report["task_id"].as_u64().ok_or("missing prefix task")?,
            report["job_id"].as_str().ok_or("missing prefix job")?,
        )?;
        if report["operation"] != "exec" || report["terminal"] != true {
            return Err(format!("unconfirmed prefix job {job}"));
        }
        if response.status.success()
            && report["phase"] == "succeeded"
            && report["exit_code"] == 0
            && let Some(verdict) = Verdict::read(verdict.path(), prefixes.len())
        {
            return Ok(Checks {
                verdict,
                job: Some(job),
                basis,
            });
        }
        if attempt == 1 {
            let why = super::failure::ending(&job);
            return Err(format!(
                "prefix check interrupted twice, last job {job}{why}"
            ));
        }
        eprintln!(
            "prefix job {job} interrupted{}, retrying",
            super::failure::ending(&job)
        );
    }
    unreachable!()
}

// Called by the queue's own xtask in the slot. The product's compile command
// supplies any services needed by its compiler (notably Sinex's SQLx schema).
pub(crate) fn compile(
    source: &Path,
    target: &Path,
    verdict: &Path,
    base: &str,
    prefixes: &[String],
) -> Result<(), String> {
    if prefixes.is_empty()
        || prefixes.len() > 7
        || std::iter::once(base)
            .chain(prefixes.iter().map(String::as_str))
            .any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("expected exact base and prefix commits".into());
    }
    let executable = env::current_exe().map_err(|e| e.to_string())?;
    check_in_clone(source, base, prefixes, target, || {
        let mut command = Command::new(&executable);
        command.arg("compile");
        command
    })?
    .write(verdict)
}

/// How building one tree ended, unless the machine stopped it.
enum Built {
    Yes,
    No { compiler: bool },
}

fn check_in_clone(
    source: &Path,
    base: &str,
    prefixes: &[String],
    controller_target: &Path,
    compiler: impl Fn() -> Command,
) -> Result<Verdict, String> {
    // Cargo can reuse a newer artifact for a different checkout with the
    // same relative workspace paths. Never write into the slot's own profile.
    let target = controller_target.join("prefixes");
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let root = temp.path();
    output(
        Command::new("git")
            .args(["clone", "--quiet", "--shared", "--no-checkout", "--"])
            .arg(source)
            .arg(root),
    )?;
    let git = |args: &[&str]| {
        output(Command::new("git").current_dir(root).args(args)).map(|s| s.trim().to_owned())
    };
    let checkout = |sha: &str| {
        git(&["checkout", "--quiet", "--detach", sha])?;
        Workspace::read(root)
    };
    // A kill or full disk says nothing about the tree.
    let build = |sha: &str,
                 workspace: &Workspace,
                 packages: &Option<BTreeSet<String>>|
     -> Result<Built, String> {
        let mut command = compiler();
        command
            .current_dir(root)
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_INCREMENTAL", "1")
            .env("AGENTCTL_CHECKOUT_HEAD", sha)
            .env(RESULT_ENV, "json");
        // A package the change adds does not exist before it.
        let selected: Vec<_> = workspace
            .members()
            .map(|(name, _)| name)
            .filter(|name| packages.as_ref().is_some_and(|p| p.contains(*name)))
            .flat_map(|name| ["-p", name])
            .collect();
        if packages.is_none() {
            command.arg("--workspace");
        } else if selected.is_empty() {
            return Ok(Built::Yes);
        }
        let run = command
            .args(selected)
            .arg("--tests")
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| e.to_string())?;
        if git(&["rev-parse", "HEAD"])? != sha
            || !git(&["status", "--porcelain", "--untracked-files=all"])?.is_empty()
        {
            return Err(format!("{sha} changed during compilation"));
        }
        if run.status.success() {
            return Ok(Built::Yes);
        }
        let result = String::from_utf8_lossy(&run.stdout);
        let result = result
            .lines()
            .next_back()
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .unwrap_or_default();
        match (run.status.code(), result["compiler_errors"].as_u64()) {
            (Some(1), Some(errors)) if result["machine_fault"].is_null() => Ok(Built::No {
                compiler: errors > 0,
            }),
            _ => Err(format!(
                "compiling {sha} was interrupted: {}",
                result["machine_fault"]
                    .as_str()
                    .map_or_else(|| run.status.to_string(), str::to_owned)
            )),
        }
    };
    let mut verdict = Verdict::default();
    // A passing, unrelated package cannot clear a previous inconclusive
    // build. Track it separately so it cannot hide a new failure, either.
    let mut unresolved = BTreeSet::new();
    let mut parent = base;
    for (index, sha) in prefixes.iter().enumerate() {
        let start = Instant::now();
        if git(&["show", "-s", "--format=%P", sha])? != parent {
            return Err(format!("unexpected prefix parent for {sha}"));
        }
        let change = inputs::changed(root, parent, sha)?;
        if change == inputs::Change::Reuse {
            eprintln!("prefix {sha} has the same compiler inputs as {parent}");
            parent = sha;
            continue;
        }
        let workspace = checkout(sha)?;
        // Filter before computing package reach. Otherwise an ordinary guide
        // in a tooling PR can pull the entire application into this build.
        let selection = workspace.changed_where(parent, |file| {
            change == inputs::Change::Embedded || !inputs::document(file)
        })?;
        // A build script or macro can name inputs unknown to the test selector.
        let packages = if change == inputs::Change::Embedded && selection.is_empty() {
            None
        } else {
            workspace.packages_to_build(&selection)
        };
        // Blame a change only if the tree without it builds and the tree with
        // it fails again.
        let mut passed = true;
        if let Built::No { .. } = build(sha, &workspace, &packages)? {
            if let Built::No { .. } = build(parent, &checkout(parent)?, &packages)? {
                eprintln!("neither {sha} nor {parent} before it builds");
                passed = false;
            } else if let Built::No { compiler } = build(sha, &checkout(sha)?, &packages)? {
                eprintln!("prefix {sha} does not build, {parent} before it does");
                verdict.rejected = Some(Rejected { index, compiler });
                return Ok(verdict);
            }
        }
        for (name, _) in workspace.members() {
            if packages
                .as_ref()
                .is_none_or(|selected| selected.contains(name))
            {
                if passed {
                    unresolved.remove(name);
                } else {
                    unresolved.insert(name.to_owned());
                }
            }
        }
        let found = if unresolved.is_empty() {
            "checked"
        } else {
            verdict.unchecked.push(index);
            "could not judge"
        };
        eprintln!(
            "{found} prefix {sha} in {:.2}s",
            start.elapsed().as_secs_f64()
        );
        parent = sha;
    }
    Ok(verdict)
}

#[cfg(test)]
mod tests;
