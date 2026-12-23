use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use git_identity::{
    Identity, KnownRoots, Unavailable, observe_reusing, remote, root_commits, root_set,
    without_credentials,
};

const BUDGET: Duration = Duration::from_secs(20);

/// An observation without remembered roots.
fn observe_for(dir: &Path, budget: Duration) -> Result<Identity, Unavailable> {
    observe_reusing(dir, Instant::now() + budget, None).map(|(identity, _)| identity)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
}

fn commit(dir: &Path, name: &str) -> String {
    std::fs::write(dir.join(name), name).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", name]);
    git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn git_identity_strips_url_credentials() {
    assert_eq!(
        without_credentials("https://user:secret@github.com/a/b.git"),
        "https://github.com/a/b.git"
    );
    assert_eq!(
        without_credentials("ssh://git:token@host.example/a/b"),
        "ssh://host.example/a/b"
    );
    assert_eq!(
        without_credentials("git@github.com:a/b.git"),
        "git@github.com:a/b.git"
    );
    assert_eq!(
        without_credentials("https://github.com/a/b@v1"),
        "https://github.com/a/b@v1"
    );

    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    commit(dir.path(), "a");
    git(
        dir.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://user:secret@example.invalid/x.git",
        ],
    );
    let identity = observe_for(dir.path(), BUDGET).unwrap();
    assert_eq!(
        identity.remote.as_deref(),
        Some("https://example.invalid/x.git")
    );
}

#[test]
fn git_identity_reads_a_plain_repository() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    let head = commit(dir.path(), "b");
    let identity = observe_for(&dir.path().join("."), BUDGET).unwrap();
    assert_eq!(identity.root_commits, vec![root]);
    assert_eq!(identity.head, head);
    assert_eq!(identity.branch.as_deref(), Some("main"));
    assert_eq!(identity.remote, None);
    assert!(identity.common_dir.ends_with(".git"));
}

#[test]
fn git_identity_roots_are_every_root_sorted() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let first = commit(dir.path(), "a");
    git(dir.path(), &["checkout", "-q", "--orphan", "other"]);
    git(dir.path(), &["rm", "-q", "-rf", "."]);
    let second = commit(dir.path(), "b");
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "-q",
            "--allow-unrelated-histories",
            "-m",
            "m",
            "other",
        ],
    );
    let mut expected = vec![first, second];
    expected.sort();
    let identity = observe_for(dir.path(), BUDGET).unwrap();
    assert_eq!(identity.root_commits, expected);
}

#[test]
fn git_identity_roots_exclude_shallow_boundary() {
    let origin = tempfile::tempdir().unwrap();
    repo(origin.path());
    let root = commit(origin.path(), "a");
    commit(origin.path(), "b");
    commit(origin.path(), "c");
    let full = observe_for(origin.path(), BUDGET).unwrap();
    assert_eq!(full.root_commits, vec![root.clone()]);

    let clone = tempfile::tempdir().unwrap();
    let url = format!("file://{}", origin.path().display());
    git(clone.path(), &["clone", "-q", "--depth", "1", &url, "."]);
    let shallow = observe_for(clone.path(), BUDGET).unwrap();
    assert!(
        shallow.root_commits.is_empty(),
        "a boundary commit is not a root: {:?}",
        shallow.root_commits
    );
    git(clone.path(), &["fetch", "-q", "--unshallow"]);
    let unshallowed = observe_for(clone.path(), BUDGET).unwrap();
    assert_eq!(unshallowed.root_commits, vec![root]);
}

#[test]
fn root_set_drops_boundaries_and_repeats() {
    assert_eq!(root_set("b\na\nb\n\n", "a\n"), vec!["b".to_owned()]);
    assert_eq!(root_set("c\nb\n", ""), vec!["b".to_owned(), "c".to_owned()]);
}

#[test]
fn outside_a_repository_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let observed = observe_for(dir.path(), BUDGET);
    assert!(
        matches!(observed, Err(Unavailable::NotARepository)),
        "{observed:?}"
    );
}

#[test]
fn a_passed_deadline_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    commit(dir.path(), "a");
    let observed = observe_for(dir.path(), Duration::ZERO);
    assert!(
        matches!(observed, Err(Unavailable::DeadlinePassed)),
        "{observed:?}"
    );
}

#[test]
fn an_identity_serializes_with_plain_field_names() {
    let identity = git_identity::Identity {
        common_dir: "/r/.git".into(),
        root_commits: vec!["a".into()],
        head: "h".into(),
        branch: None,
        remote: None,
        remote_unavailable: None,
    };
    let value = serde_json::to_value(&identity).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"common_dir":"/r/.git","root_commits":["a"],"head":"h","branch":null,"remote":null})
    );
}

#[test]
fn the_parts_answer_alone() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let deadline = std::time::Instant::now() + BUDGET;
    assert_eq!(
        git_identity::root_commits(dir.path(), deadline).unwrap(),
        Vec::<String>::new()
    );
    git(
        dir.path(),
        &["remote", "add", "origin", "https://u:p@example.invalid/r"],
    );
    assert_eq!(
        git_identity::remote(dir.path(), deadline).unwrap(),
        Some("https://example.invalid/r".to_owned())
    );
    let root = commit(dir.path(), "a");
    assert_eq!(
        git_identity::root_commits(dir.path(), deadline).unwrap(),
        vec![root]
    );
}

#[test]
fn the_same_head_reuses_roots_but_reads_current_branch_and_remote() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    let (_, mut known) = observe_reusing(dir.path(), Instant::now() + BUDGET, None).unwrap();
    known.root_commits.push("known-root-sentinel".into());
    git(dir.path(), &["branch", "-m", "renamed"]);
    git(
        dir.path(),
        &["remote", "add", "origin", "https://u:p@example.invalid/r"],
    );
    let (identity, next) =
        observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&known)).unwrap();
    let mut expected = vec![root.clone(), "known-root-sentinel".into()];
    expected.sort();
    assert_eq!(identity.root_commits, expected);
    assert_eq!(identity.head, root);
    assert_eq!(identity.branch.as_deref(), Some("renamed"));
    assert_eq!(
        identity.remote.as_deref(),
        Some("https://example.invalid/r")
    );
    assert_eq!(next.root_commits, identity.root_commits);
    assert_eq!(next.head, identity.head);
    assert!(next.shallow.is_empty());
}

#[test]
fn a_fast_forward_with_no_new_roots_keeps_the_known_set() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    let (_, mut known) = observe_reusing(dir.path(), Instant::now() + BUDGET, None).unwrap();
    known.root_commits.push("known-root-sentinel".into());
    let head = commit(dir.path(), "b");
    let (identity, next) =
        observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&known)).unwrap();
    let mut expected = vec![root, "known-root-sentinel".into()];
    expected.sort();
    assert_eq!(identity.root_commits, expected);
    assert_eq!(identity.head, head);
    assert_eq!(next.head, head);
}

#[test]
fn a_fast_forward_merge_adds_only_its_new_root() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let first = commit(dir.path(), "a");
    let (_, mut known) = observe_reusing(dir.path(), Instant::now() + BUDGET, None).unwrap();
    known.root_commits.push("known-root-sentinel".into());
    git(dir.path(), &["checkout", "-q", "--orphan", "other"]);
    git(dir.path(), &["rm", "-q", "-rf", "."]);
    let second = commit(dir.path(), "b");
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "-q",
            "--allow-unrelated-histories",
            "-m",
            "merge",
            "other",
        ],
    );
    let (identity, _) = observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&known)).unwrap();
    let mut expected = vec![first, second, "known-root-sentinel".into()];
    expected.sort();
    assert_eq!(identity.root_commits, expected);
}

#[test]
fn an_unrelated_head_discards_the_known_roots() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    commit(dir.path(), "a");
    let (_, mut known) = observe_reusing(dir.path(), Instant::now() + BUDGET, None).unwrap();
    known.root_commits.push("known-root-sentinel".into());
    git(dir.path(), &["checkout", "-q", "--orphan", "other"]);
    git(dir.path(), &["rm", "-q", "-rf", "."]);
    let second = commit(dir.path(), "b");
    let (identity, next) =
        observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&known)).unwrap();
    assert_eq!(identity.root_commits, std::slice::from_ref(&second));
    assert_eq!(next.root_commits, std::slice::from_ref(&second));
    assert_eq!(next.head, second);
}

#[test]
fn changed_shallow_boundaries_rebuild_roots_even_with_the_same_head() {
    let origin = tempfile::tempdir().unwrap();
    repo(origin.path());
    let root = commit(origin.path(), "a");
    commit(origin.path(), "b");
    let head = commit(origin.path(), "c");
    let clone = tempfile::tempdir().unwrap();
    let url = format!("file://{}", origin.path().display());
    git(clone.path(), &["clone", "-q", "--depth", "1", &url, "."]);
    let (_, mut known) = observe_reusing(clone.path(), Instant::now() + BUDGET, None).unwrap();
    assert!(!known.shallow.is_empty());
    known.root_commits.push("known-root-sentinel".into());
    git(clone.path(), &["fetch", "-q", "--deepen", "1"]);
    let (identity, next) =
        observe_reusing(clone.path(), Instant::now() + BUDGET, Some(&known)).unwrap();
    assert_eq!(identity.head, head);
    assert!(identity.root_commits.is_empty());
    assert_ne!(next.shallow, known.shallow);
    git(clone.path(), &["fetch", "-q", "--unshallow"]);
    let (identity, complete) =
        observe_reusing(clone.path(), Instant::now() + BUDGET, Some(&next)).unwrap();
    assert_eq!(identity.head, head);
    assert_eq!(identity.root_commits, [root]);
    assert!(complete.shallow.is_empty());
}

#[test]
fn legacy_grafts_do_not_change_original_roots_or_the_reused_answer() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    let head = commit(dir.path(), "b");
    let (_, known) = observe_reusing(dir.path(), Instant::now() + BUDGET, None).unwrap();
    std::fs::write(dir.path().join(".git/info/grafts"), format!("{head}\n")).unwrap();
    assert_eq!(
        git(dir.path(), &["rev-list", "--max-parents=0", "HEAD"]),
        head
    );
    let full = observe_for(dir.path(), BUDGET).unwrap();
    let (reused, _) = observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&known)).unwrap();
    assert_eq!(full.root_commits, [root]);
    assert_eq!(reused, full);
}

#[test]
fn an_incomplete_walk_is_unavailable_instead_of_an_empty_known_set() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    commit(dir.path(), "b");
    let object = dir
        .path()
        .join(".git/objects")
        .join(&root[..2])
        .join(&root[2..]);
    std::fs::rename(object, dir.path().join("held-root-object")).unwrap();
    let observed = observe_reusing(dir.path(), Instant::now() + BUDGET, None);
    assert!(
        matches!(&observed, Err(Unavailable::GitFailed { code: Some(128), stderr }) if !stderr.is_empty()),
        "{observed:?}"
    );
}

#[test]
fn a_repository_without_a_commit_is_not_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let observed = observe_for(dir.path(), BUDGET);
    assert!(
        matches!(observed, Err(Unavailable::NotARepository)),
        "{observed:?}"
    );
    assert_eq!(
        root_commits(dir.path(), Instant::now() + BUDGET).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_broken_configuration_is_reported_as_git_failing() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    commit(dir.path(), "a");
    std::fs::write(dir.path().join(".git/config"), "[core\nbroken").unwrap();
    for observed in [
        observe_for(dir.path(), BUDGET).map(drop),
        remote(dir.path(), Instant::now() + BUDGET).map(drop),
        root_commits(dir.path(), Instant::now() + BUDGET).map(drop),
    ] {
        let Err(error) = observed else {
            panic!("a broken configuration gave an answer")
        };
        let message = error.to_string();
        assert!(message.starts_with("git failed: 128: "), "{message}");
        assert!(message.contains("config"), "{message}");
    }
}

#[test]
fn expected_negative_answers_are_not_failures() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    let head = commit(dir.path(), "b");
    git(dir.path(), &["checkout", "-q", "--detach"]);
    let identity = observe_for(dir.path(), BUDGET).unwrap();
    assert_eq!(identity.branch, None);
    assert_eq!(identity.remote, None);
    assert_eq!(remote(dir.path(), Instant::now() + BUDGET).unwrap(), None);
    // A known head that is not an ancestor of HEAD makes a full walk.
    let unrelated = KnownRoots {
        head: head.clone(),
        shallow: String::new(),
        root_commits: vec!["unrelated".to_owned()],
    };
    git(dir.path(), &["checkout", "-q", &root]);
    let (identity, _) =
        observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&unrelated)).unwrap();
    assert_eq!(identity.root_commits, [root]);
}

#[test]
fn failures_name_their_cause() {
    let error = Unavailable::GitFailed {
        code: Some(128),
        stderr: "fatal: detected dubious ownership".to_owned(),
    };
    assert_eq!(
        error.to_string(),
        "git failed: 128: fatal: detected dubious ownership"
    );
    let missing = Unavailable::GitMissing(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    assert!(std::error::Error::source(&missing).is_some());
    assert!(
        missing
            .to_string()
            .starts_with("git could not be started: ")
    );
}

#[test]
fn a_remembered_head_git_no_longer_has_rebuilds_the_roots() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    let missing = KnownRoots {
        head: "0123456789012345678901234567890123456789".to_owned(),
        shallow: String::new(),
        root_commits: vec!["stale".to_owned()],
    };
    let (identity, known) =
        observe_reusing(dir.path(), Instant::now() + BUDGET, Some(&missing)).unwrap();
    assert_eq!(identity.root_commits, std::slice::from_ref(&root));
    assert_eq!(known.root_commits, [root]);
}

#[test]
fn a_remote_git_refuses_to_show_leaves_the_rest_of_the_identity() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let root = commit(dir.path(), "a");
    git(
        dir.path(),
        &["remote", "add", "origin", "https://u:p@example.invalid/r"],
    );
    git(dir.path(), &["config", "transfer.credentialsInUrl", "die"]);
    let identity = observe_for(dir.path(), BUDGET).unwrap();
    assert_eq!(identity.root_commits, [root]);
    assert_eq!(identity.branch.as_deref(), Some("main"));
    assert_eq!(identity.remote, None);
    let reason = identity.remote_unavailable.unwrap();
    assert!(reason.starts_with("git failed: 128: "), "{reason}");
    assert!(reason.contains("plaintext credentials"), "{reason}");
    assert!(!reason.contains(":p@"), "{reason}");
}

#[test]
fn a_failure_keeps_only_the_last_lines_of_stderr_without_trace_output() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    commit(dir.path(), "a");
    std::fs::write(dir.path().join(".git/config"), "[core\nbroken").unwrap();
    // SAFETY: only this test's own Git children read the variable, and
    // nextest runs each test in its own process.
    unsafe { std::env::set_var("GIT_TRACE", "1") };
    let observed = observe_for(dir.path(), BUDGET);
    unsafe { std::env::remove_var("GIT_TRACE") };
    let Err(Unavailable::GitFailed { stderr, .. }) = observed else {
        panic!("{observed:?}")
    };
    assert!(stderr.lines().count() <= 2, "{stderr}");
    assert!(stderr.len() <= git_identity::STDERR_KEPT, "{stderr}");
    assert!(!stderr.contains("trace"), "{stderr}");
}

#[test]
fn head_and_branch_are_observed_together_while_the_branch_switches() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    let a = commit(dir.path(), "a");
    git(dir.path(), &["branch", "other"]);
    let b = commit(dir.path(), "b");
    // `main` is at b, `other` at a; switching HEAD's symbolic ref alone moves
    // both facts at once.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let switcher = {
        let (path, stop) = (dir.path().to_path_buf(), stop.clone());
        std::thread::spawn(move || {
            let mut flip = false;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let target = if flip {
                    "refs/heads/main"
                } else {
                    "refs/heads/other"
                };
                git(&path, &["symbolic-ref", "HEAD", target]);
                flip = !flip;
            }
        })
    };
    let mut mismatched = Vec::new();
    for _ in 0..60 {
        let identity = observe_for(dir.path(), BUDGET).unwrap();
        let expected = match identity.branch.as_deref() {
            Some("main") => &b,
            Some("other") => &a,
            other => panic!("unexpected branch {other:?}"),
        };
        if &identity.head != expected {
            mismatched.push((identity.head, identity.branch));
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    switcher.join().unwrap();
    assert!(
        mismatched.is_empty(),
        "never observed together: {mismatched:?}"
    );
}
