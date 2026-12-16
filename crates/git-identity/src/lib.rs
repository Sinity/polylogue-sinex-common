//! Which Git repository a directory belongs to.
//!
//! Polylogue joins sessions to repositories and Sinex attributes shell
//! commands to projects by the same facts, so both products ask this crate.
//! When each product computed them itself they disagreed: one stored the
//! remote URL with its credentials, one took only the first-parent root
//! commit, and two counted shallow-clone boundaries as roots.
//!
//! The rules:
//!
//! - **Root commits** are every commit reachable from `HEAD` that has no
//!   parent, sorted and without repeats, leaving out the boundary commits of
//!   a shallow clone. A boundary commit has parents the clone did not fetch,
//!   so it is not a root, and a shallow clone of a repository must not look
//!   like a different repository. A set rather than one commit, because a
//!   set is stable when histories are merged in either direction, while the
//!   first-parent root changes with the direction of a merge. Two
//!   directories belong to the same repository when their sets share a
//!   commit. A shallow clone whose history reaches no real root has an empty
//!   set.
//! - **Remote** is the `origin` URL with any user and password removed from
//!   a `scheme://` URL. An scp-like `git@host:path` names no secret and is
//!   kept.
//! - Git runs with the repository environment variables removed and
//!   replacement objects, legacy grafts and lazy fetching off, so a caller's `GIT_DIR` or a
//!   partial clone cannot change the answer or reach the network. Output goes
//!   to a temporary file, so a large answer never blocks the child, and every
//!   query shares one deadline.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// What Git says about the repository holding a directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// The repository's common directory, absolute: the same for every
    /// worktree of one repository.
    pub common_dir: String,
    /// The root commits reachable from `HEAD`, sorted, shallow boundaries
    /// left out.
    pub root_commits: Vec<String>,
    /// The commit `HEAD` names.
    pub head: String,
    /// The checked-out branch; none when `HEAD` is detached.
    pub branch: Option<String>,
    /// The `origin` remote without credentials; none when there is none or
    /// it could not be read.
    pub remote: Option<String>,
    /// Why the `origin` remote could not be read (as with
    /// `transfer.credentialsInUrl=die`); none when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_unavailable: Option<String>,
}

/// Previously observed roots, reusable only with the same shallow state.
/// Branch and remote are always read again; these are not cached identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownRoots {
    pub head: String,
    pub shallow: String,
    pub root_commits: Vec<String>,
}

/// Why no identity could be read.
#[derive(Debug)]
pub enum Unavailable {
    /// The directory is not inside a repository, or the repository has no
    /// commit yet.
    NotARepository,
    /// Git could not be started.
    GitMissing(std::io::Error),
    /// The deadline passed before Git answered.
    DeadlinePassed,
    /// Git's answer was not text, or it or a temporary file could not be
    /// read, written or waited for.
    Unreadable(std::io::Error),
    /// Git ran and failed, for example on dubious ownership, a corrupt
    /// repository or a broken configuration.
    GitFailed {
        /// The exit code; none when Git was ended by a signal.
        code: Option<i32>,
        /// The last two lines Git wrote to stderr, at most
        /// [`STDERR_KEPT`] bytes: the reason, without trace output.
        stderr: String,
    },
}

/// At most how many bytes of Git's stderr a [`Unavailable::GitFailed`] keeps.
pub const STDERR_KEPT: usize = 512;
/// How much of the end of stderr is read to find its last lines.
const STDERR_READ: u64 = 4096;

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unavailable::NotARepository => f.write_str("not in a repository with a commit"),
            Unavailable::GitMissing(error) => write!(f, "git could not be started: {error}"),
            Unavailable::DeadlinePassed => f.write_str("git did not answer before the deadline"),
            Unavailable::Unreadable(error) => write!(f, "git's answer could not be read: {error}"),
            Unavailable::GitFailed { code, stderr } => {
                match code {
                    Some(code) => write!(f, "git failed: {code}")?,
                    None => f.write_str("git failed: killed by a signal")?,
                }
                if stderr.is_empty() {
                    Ok(())
                } else {
                    write!(f, ": {stderr}")
                }
            }
        }
    }
}

impl std::error::Error for Unavailable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Unavailable::GitMissing(error) | Unavailable::Unreadable(error) => Some(error),
            _ => None,
        }
    }
}

/// Reads the identity of the repository holding `dir`, giving up at
/// `deadline`.
pub fn observe(dir: &Path, deadline: Instant) -> Result<Identity, Unavailable> {
    observe_reusing(dir, deadline, None).map(|(identity, _)| identity)
}

/// Observe current metadata, reusing roots or extending them after a fast
/// forward. A changed shallow file or unrelated history requires a full walk.
pub fn observe_reusing(
    dir: &Path,
    deadline: Instant,
    known: Option<&KnownRoots>,
) -> Result<(Identity, KnownRoots), Unavailable> {
    let run = |args: &[&str], negative: &[i32]| git(dir, args, negative, deadline, None);
    let common_dir = answer(run(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &[],
    ))?;
    let position = || -> Result<(String, Option<String>), Unavailable> {
        // The commit is resolved through the branch read, not `HEAD` again,
        // so one sample cannot straddle a switch.
        let reference =
            run(&["symbolic-ref", "--quiet", "HEAD"], &[1])?.filter(|name| !name.is_empty());
        let head = match &reference {
            Some(reference) => required(run(
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{reference}^{{commit}}"),
                ],
                &[1],
            ))?,
            None => required(run(HEAD, &[1]))?,
        };
        let branch = reference.map(|name| {
            name.strip_prefix("refs/heads/")
                .map_or(name.clone(), str::to_owned)
        });
        Ok((head, branch))
    };
    // HEAD and its branch are read before and after the walk; a checkout
    // that moved meanwhile is observed again, so the identity never pairs a
    // commit with a branch it was not seen on.
    let mut before = position()?;
    let (head, branch, shallow, root_commits) = loop {
        let shallow = shallow_state(&common_dir)?;
        let roots = root_commits_of(dir, &before.0, &shallow, known, deadline)?;
        let after = position()?;
        if after == before {
            let (head, branch) = after;
            break (head, branch, shallow, roots);
        }
        before = after;
    };
    // A remote Git refuses to show leaves the rest of the identity standing.
    let (remote, remote_unavailable) = match remote(dir, deadline) {
        Ok(remote) => (remote, None),
        Err(error @ Unavailable::GitFailed { .. }) => (None, Some(error.to_string())),
        Err(error) => return Err(error),
    };
    let known = KnownRoots {
        head: head.clone(),
        shallow,
        root_commits: root_commits.clone(),
    };
    Ok((
        Identity {
            common_dir,
            root_commits,
            head,
            branch,
            remote,
            remote_unavailable,
        },
        known,
    ))
}

/// The root commits reachable from `HEAD` in the repository holding `dir`,
/// sorted, shallow boundaries left out. Empty when `HEAD` names no commit or
/// the history reaches no real root.
pub fn root_commits(dir: &Path, deadline: Instant) -> Result<Vec<String>, Unavailable> {
    match git(dir, HEAD, &[1], deadline, None)? {
        Some(head) if !head.is_empty() => {
            let common = answer(git(
                dir,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                &[],
                deadline,
                None,
            ))?;
            root_commits_of(dir, &head, &shallow_state(&common)?, None, deadline)
        }
        _ => Ok(Vec::new()),
    }
}

/// The `origin` remote of the repository holding `dir`, with credentials
/// removed; none when there is no `origin`.
pub fn remote(dir: &Path, deadline: Instant) -> Result<Option<String>, Unavailable> {
    // `git remote get-url` exits 2 when the remote does not exist.
    Ok(
        git(dir, &["remote", "get-url", "origin"], &[2], deadline, None)?
            .filter(|url| !url.is_empty())
            .map(|url| without_credentials(&url)),
    )
}

fn shallow_state(common_dir: &str) -> Result<String, Unavailable> {
    match fs::read_to_string(Path::new(common_dir).join("shallow")) {
        Ok(shallow) => Ok(shallow),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(Unavailable::Unreadable(error)),
    }
}

fn root_commits_of(
    dir: &Path,
    head: &str,
    shallow: &str,
    known: Option<&KnownRoots>,
    deadline: Instant,
) -> Result<Vec<String>, Unavailable> {
    if Instant::now() >= deadline {
        return Err(Unavailable::DeadlinePassed);
    }
    let known = known.filter(|known| known.shallow == shallow);
    if let Some(known) = known.filter(|known| known.head == head) {
        let mut roots = known.root_commits.clone();
        roots.sort();
        roots.dedup();
        return Ok(roots);
    }
    // Git must walk the captured boundary state, not a different file installed
    // by a concurrent fetch while the query runs.
    let mut snapshot = tempfile::NamedTempFile::new().map_err(Unavailable::Unreadable)?;
    snapshot
        .write_all(shallow.as_bytes())
        .map_err(Unavailable::Unreadable)?;
    let run =
        |args: &[&str], negative: &[i32]| git(dir, args, negative, deadline, Some(snapshot.path()));
    let mut roots = Vec::new();
    // A remembered head Git cannot use (collected, amended away, another
    // clone) is no reason to fail: the full walk does not need it.
    let extends =
        |known: &KnownRoots| match run(&["merge-base", "--is-ancestor", &known.head, head], &[1]) {
            Ok(answer) => Ok(answer.is_some()),
            Err(Unavailable::GitFailed { .. }) => Ok(false),
            Err(error) => Err(error),
        };
    let exclude = match known {
        Some(known) if extends(known)? => {
            roots.extend(known.root_commits.iter().cloned());
            Some(format!("^{}", known.head))
        }
        _ => None,
    };
    let mut arguments = vec!["rev-list", "--max-parents=0", head];
    if let Some(exclude) = &exclude {
        arguments.push(exclude);
    }
    let observed = answer(run(&arguments, &[]))?;
    roots.extend(root_set(&observed, shallow));
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// Reads the identity with a time budget instead of a deadline.
pub fn observe_within(dir: &Path, budget: Duration) -> Result<Identity, Unavailable> {
    observe(dir, Instant::now() + budget)
}

/// The sorted root set from `git rev-list --max-parents=0` output, leaving
/// out every commit the shallow file lists as a boundary.
pub fn root_set(rev_list: &str, shallow: &str) -> Vec<String> {
    let boundaries: std::collections::BTreeSet<&str> = shallow.lines().map(str::trim).collect();
    let roots: std::collections::BTreeSet<&str> = rev_list
        .lines()
        .map(str::trim)
        .filter(|id| !id.is_empty() && !boundaries.contains(id))
        .collect();
    roots.into_iter().map(str::to_owned).collect()
}

/// A remote URL without the user and password a `scheme://` URL may carry.
/// An scp-like `git@host:path` names no secret and is kept.
pub fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    match rest[..host_end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

/// The nearest directory at or above `dir` that holds `.git` (a directory,
/// or the file a worktree has).
pub fn repository_of(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Names the commit `HEAD` names; exits 1 without output when there is none.
const HEAD: &[&str] = &["rev-parse", "--verify", "--quiet", "HEAD"];

fn required(answer: Result<Option<String>, Unavailable>) -> Result<String, Unavailable> {
    answer?
        .filter(|text| !text.is_empty())
        .ok_or(Unavailable::NotARepository)
}

/// The answer of a query that has no expected negative exit.
fn answer(answer: Result<Option<String>, Unavailable>) -> Result<String, Unavailable> {
    Ok(answer?.expect("a query without negative exits answers or fails"))
}

/// Runs one Git query. `Ok(None)` means Git gave one of the `negative` exit
/// codes, the query's expected "no"; a successful answer can be empty (as
/// with --is-ancestor). Any other failure is an error: outside a repository
/// `NotARepository`, otherwise `GitFailed` with Git's exit code and the end
/// of its stderr.
fn git(
    dir: &Path,
    args: &[&str],
    negative: &[i32],
    deadline: Instant,
    shallow: Option<&Path>,
) -> Result<Option<String>, Unavailable> {
    if Instant::now() >= deadline {
        return Err(Unavailable::DeadlinePassed);
    }
    let mut output = tempfile::tempfile().map_err(Unavailable::Unreadable)?;
    let mut errors = tempfile::tempfile().map_err(Unavailable::Unreadable)?;
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::from(
            errors.try_clone().map_err(Unavailable::Unreadable)?,
        ))
        .stdout(Stdio::from(
            output.try_clone().map_err(Unavailable::Unreadable)?,
        ));
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
    ] {
        command.env_remove(name);
    }
    // Trace output would fill stderr, and with it the kept reason.
    for (name, _) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("GIT_TRACE"))
        {
            command.env_remove(name);
        }
    }
    // Untranslated messages, so "not a git repository" can be recognized.
    command
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env(
            "GIT_GRAFT_FILE",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        );
    if let Some(shallow) = shallow {
        command.env("GIT_SHALLOW_FILE", shallow);
    }
    let mut child = command.spawn().map_err(Unavailable::GitMissing)?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            waited => {
                // Git can exit between try_wait and kill. Reap it in either case.
                if let Err(error) = child.kill()
                    && child.try_wait().map_err(Unavailable::Unreadable)?.is_none()
                {
                    return Err(Unavailable::Unreadable(error));
                }
                child.wait().map_err(Unavailable::Unreadable)?;
                return Err(match waited {
                    Err(error) => Unavailable::Unreadable(error),
                    _ => Unavailable::DeadlinePassed,
                });
            }
        }
    };
    if !status.success() {
        if let Some(code) = status.code()
            && negative.contains(&code)
        {
            return Ok(None);
        }
        let stderr = stderr_tail(&mut errors).map_err(Unavailable::Unreadable)?;
        if stderr.contains("not a git repository") {
            return Err(Unavailable::NotARepository);
        }
        return Err(Unavailable::GitFailed {
            code: status.code(),
            stderr,
        });
    }
    output.rewind().map_err(Unavailable::Unreadable)?;
    let mut text = String::new();
    output
        .read_to_string(&mut text)
        .map_err(Unavailable::Unreadable)?;
    let text = text.strip_suffix('\n').unwrap_or(&text).to_owned();
    Ok(Some(text))
}

/// The last two non-empty lines Git wrote to stderr, at most
/// [`STDERR_KEPT`] bytes, cut at a character boundary from the front.
fn stderr_tail(errors: &mut fs::File) -> std::io::Result<String> {
    let length = errors.seek(SeekFrom::End(0))?;
    errors.seek(SeekFrom::Start(length.saturating_sub(STDERR_READ)))?;
    let mut tail = Vec::new();
    errors.read_to_end(&mut tail)?;
    let text = String::from_utf8_lossy(&tail);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let kept = lines[lines.len().saturating_sub(2)..].join("\n");
    let mut start = kept.len().saturating_sub(STDERR_KEPT);
    while !kept.is_char_boundary(start) {
        start += 1;
    }
    Ok(kept[start..].to_owned())
}
