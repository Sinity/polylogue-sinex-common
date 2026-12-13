//! The landing script's workflow modes, `--staged` and `--mark`, run against
//! a stand-in for `gh` that answers each API path from a JSON file and
//! records what would be posted.
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

const REPO: &str = "owner/archives";
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/land.sh");
const QUEUE: &str = "landing-queue@users.noreply.github.com";

fn sha(c: char) -> String {
    std::iter::repeat_n(c, 40).collect()
}

/// A stand-in `gh api`: GET answers from `<dir>/<path>.json` through jq,
/// POST appends the path and fields to `<dir>/posts`.
const FAKE_GH: &str = r#"#!/usr/bin/env bash
set -eu
[ "$1" = api ] || exit 2
shift
method=GET path= expression= fields=()
while [ $# -gt 0 ]; do
    case $1 in
        --method) method=$2; shift 2 ;;
        --jq) expression=$2; shift 2 ;;
        -f|-F|-H) fields+=("$2"); shift 2 ;;
        *) path=$1; shift ;;
    esac
done
if [ "$method" = POST ]; then
    printf '%s %s\n' "$path" "${fields[*]}" >> "$FAKE_GH/posts"
    exit 0
fi
file="$FAKE_GH/${path%%\?*}.json"
[ -f "$file" ] || { echo "no answer for $path" >&2; exit 1; }
if [ -n "$expression" ]; then jq -r "$expression" "$file"; else cat "$file"; fi
"#;

struct Github {
    dir: tempfile::TempDir,
}

impl Github {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("bin/gh");
        fs::create_dir_all(gh.parent().unwrap()).unwrap();
        fs::write(&gh, FAKE_GH).unwrap();
        Command::new("chmod").arg("+x").arg(&gh).status().unwrap();
        Github { dir }
    }

    fn answer(&self, path: &str, value: Value) {
        let file = self.dir.path().join(format!("api/{path}.json"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, value.to_string()).unwrap();
    }

    /// Runs the script with `arguments` as the workflow run `sha` would;
    /// its standard output and the posts it made.
    fn run(&self, sha: &str, arguments: &[&str]) -> (String, Vec<String>) {
        self.run_attempt(sha, "2", arguments)
    }

    /// As [`Self::run`], as attempt `attempt` of the workflow run.
    fn run_attempt(&self, sha: &str, attempt: &str, arguments: &[&str]) -> (String, Vec<String>) {
        let bin: PathBuf = self.dir.path().join("bin");
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let output = Command::new("bash")
            .arg(SCRIPT)
            .args(arguments)
            .env("PATH", path)
            .env("FAKE_GH", self.dir.path().join("api"))
            .env("GITHUB_SHA", sha)
            .env("GITHUB_REPOSITORY", REPO)
            .env("GITHUB_REF_NAME", "master")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_RUN_ID", "36")
            .env("GITHUB_RUN_ATTEMPT", attempt)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let posts = fs::read_to_string(self.dir.path().join("api/posts")).unwrap_or_default();
        (
            String::from_utf8(output.stdout).unwrap(),
            posts.lines().map(str::to_owned).collect(),
        )
    }
}

fn staging_run(staged: &str) -> Value {
    json!({
        "id": 36, "run_attempt": 2,
        "path": ".github/workflows/check.yml", "event": "workflow_dispatch",
        "status": "completed", "conclusion": "success",
        "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO},
        "head_branch": "land-queue-example", "head_sha": staged,
        "display_title": format!("Staging {staged}"),
    })
}

fn with(mut run: Value, key: &str, value: &str) -> Value {
    run[key] = json!(value);
    run
}

/// Master's push `a…` merged #28; the staging commit `b…` holds tree `c…`
/// with #28 as its last member, and run 36 attempt 2 passed on it.
fn checked_master() -> Github {
    let (master, staged, tree) = (sha('a'), sha('b'), sha('c'));
    let github = Github::new();
    github.answer(
        &format!("repos/{REPO}/git/commits/{master}"),
        json!({"tree": {"sha": tree}}),
    );
    github.answer(
        &format!("repos/{REPO}/commits/{master}/pulls"),
        json!([{"number": 28, "merged_at": "2026-01-02T03:04:05Z",
                "merge_commit_sha": master, "base": {"ref": "master"}}]),
    );
    github.answer(
        &format!("repos/{REPO}/actions/workflows/check.yml/runs"),
        json!({"workflow_runs": [staging_run(&staged)]}),
    );
    github.answer(
        &format!("repos/{REPO}/git/commits/{staged}"),
        json!({"tree": {"sha": tree}, "message": format!("#28\n\nSource head: {}\n\nDispatch: 1-2", sha('d'))}),
    );
    github.answer(
        &format!("repos/{REPO}/actions/runs/36/attempts/2"),
        staging_run(&staged),
    );
    github
}

#[test]
fn a_master_push_finds_the_staging_run_of_its_exact_tree() {
    let github = checked_master();
    assert_eq!(github.run(&sha('a'), &["--staged"]).0, "36/attempts/2\n");
}

#[test]
fn a_master_push_reuses_no_run_of_another_tree_member_or_outcome() {
    let (master, staged) = (sha('a'), sha('b'));
    let refused: [(&str, Value); 5] = [
        (
            "git/commits/bbbb",
            json!({"tree": {"sha": sha('e')}, "message": "#28\n\nSource head: x"}),
        ),
        (
            "git/commits/bbbb",
            json!({"tree": {"sha": sha('c')}, "message": "#29\n\nSource head: x"}),
        ),
        (
            "actions/workflows/check.yml/runs",
            json!({"workflow_runs": [with(staging_run(&staged), "conclusion", "failure")]}),
        ),
        (
            "actions/runs/36/attempts/2",
            with(staging_run(&staged), "head_branch", "feature"),
        ),
        ("commits/aaaa/pulls", json!([])),
    ];
    for (path, value) in refused {
        let github = checked_master();
        let path = path.replace("bbbb", &staged).replace("aaaa", &master);
        github.answer(&format!("repos/{REPO}/{path}"), value);
        assert_eq!(github.run(&master, &["--staged"]).0, "", "{path}");
    }
}

/// The staging commit `2…` holds #29 (head `e…`) on `1…`, which holds #28
/// (head `d…`) on master's `0…`.
fn staged_batch() -> Github {
    let github = Github::new();
    let commit = |parent: char, author: &str, message: String| {
        json!({"tree": {"sha": sha('f')}, "author": {"email": author},
               "parents": [{"sha": sha(parent)}], "message": message})
    };
    for (commit_sha, parent, author, message) in [
        (
            '2',
            '1',
            QUEUE,
            format!("#29\n\nSource head: {}\n\nDispatch: 1-2", sha('e')),
        ),
        ('1', '0', QUEUE, format!("#28\n\nSource head: {}", sha('d'))),
        ('0', '9', "someone@example.org", "Earlier change".to_owned()),
    ] {
        github.answer(
            &format!("repos/{REPO}/git/commits/{}", sha(commit_sha)),
            commit(parent, author, message),
        );
    }
    github
}

#[test]
fn a_green_staging_run_marks_every_member_head_with_the_tree_it_checked() {
    let github = staged_batch();
    let (_, posts) = github.run(&sha('2'), &["--mark", "success"]);
    let status = "state=success context=check description=full check passed on merged tree ffffffffffff (staging 2222222222) target_url=https://github.com/owner/archives/actions/runs/36/attempts/2";
    assert_eq!(
        posts,
        [
            format!("repos/{REPO}/statuses/{} {status}", sha('e')),
            format!("repos/{REPO}/statuses/{} {status}", sha('d')),
        ]
    );
}

#[test]
fn a_red_staging_run_marks_only_a_pull_request_staged_alone_after_its_rerun() {
    let github = staged_batch();
    assert_eq!(
        github.run(&sha('2'), &["--mark", "failure"]).1,
        Vec::<String>::new()
    );
    // The first attempt posts nothing: the queue runs the failed jobs again.
    assert_eq!(
        github.run_attempt(&sha('1'), "1", &["--mark", "failure"]).1,
        Vec::<String>::new()
    );
    let (_, posts) = github.run(&sha('1'), &["--mark", "failure"]);
    assert_eq!(
        posts,
        [format!(
            "repos/{REPO}/statuses/{} state=failure context=check description=full check failed on merged tree ffffffffffff (staging 1111111111) target_url=https://github.com/owner/archives/actions/runs/36/attempts/2",
            sha('d')
        )]
    );
}

/// Runs the queue's `counterexample_blocks` function alone on `log`.
fn counterexamples(log: &str) -> String {
    let script = fs::read_to_string(SCRIPT).unwrap();
    let start = script.find("\ncounterexample_blocks() {").unwrap();
    let end = start + script[start..].find("\n}\n").unwrap() + 3;
    let mut child = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "set -euo pipefail\n{}\ncounterexample_blocks",
            &script[start..end]
        ))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(log.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

/// A shortened failed-job log of a Polylogue staging run: nextest prints a
/// proptest failure twice, its input on the lines after the match.
#[test]
fn a_proptest_counterexample_is_quoted_whole_once_without_log_prefixes() {
    let log = include_str!("data/proptest_failure.log");
    let quoted = counterexamples(log);
    assert!(
        quoted.starts_with("minimal failing input: case = (\n    World {\n        inputs: [\n")
    );
    assert!(
        quoted.ends_with("    ],\n    None,\n), events = 2\n"),
        "{quoted}"
    );
    assert_eq!(quoted.matches("minimal failing input").count(), 1);
    assert!(!quoted.contains("successes") && !quoted.contains("UNKNOWN STEP"));
    assert_eq!(quoted.lines().count(), 18);
}

#[test]
fn a_hypothesis_example_is_quoted_and_a_plain_failure_is_not() {
    let line = |text: &str| format!("test\tRun\t2026-01-01T00:00:00.1000000Z {text}\n");
    let hypothesis = [
        "Falsifying example: test_round_trip(",
        "    text='',",
        ")",
        "",
    ]
    .map(line)
    .concat();
    assert_eq!(
        counterexamples(&hypothesis),
        "Falsifying example: test_round_trip(\n    text='',\n)\n"
    );
    assert_eq!(
        counterexamples(&line("error: connection reset by peer")),
        ""
    );
}

#[test]
fn a_long_counterexample_is_cut_at_forty_lines() {
    let mut log = String::from("j\ts\t2026-01-01T00:00:00Z     minimal failing input: v = [\n");
    for n in 0..50 {
        log.push_str(&format!("j\ts\t2026-01-01T00:00:00Z         {n},\n"));
    }
    log.push_str("j\ts\t2026-01-01T00:00:00Z     ]\n");
    let quoted = counterexamples(&log);
    assert_eq!(quoted.lines().count(), 41);
    assert!(quoted.ends_with("    38,\n... 12 more lines\n"), "{quoted}");
}
