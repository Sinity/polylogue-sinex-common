//! Exercise the landing command against a real, disposable Git remote.
//! Only the two external services are replaced. The publisher performs its
//! own squash in a separate checkout, independent of the batch builder.
#![cfg(feature = "cli")]

use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const AGENTCTL: &str = r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "$1 $2" == 'job logs' ]]; then
    [[ "$3 $4 $5" == '42 --job-id sample_project-gate_check-abc' ]]
    echo '{"available":true,"offset":0,"text":"private diagnostic","next_offset":null}'
    exit
fi
[[ "$1 $2 $3" == 'gate check --project' && "$4" == "$PWD" && "$5" == --commit && "$7" == --json ]]
commit=$6
tree=$(git rev-parse "$commit^{tree}")
lock=$(git show "$commit:flake.lock" | sha256sum | cut -d' ' -f1)
digest=$(printf '%s' "$commit" | sha256sum | cut -d' ' -f1)
echo "$commit $tree $digest" >> "$LAB/checks"
if [[ $CASE == unavailable && $commit == "$OTHER" ]]; then
    echo '{"error":"host unavailable"}'
    exit 1
fi
if [[ $CASE == broken || ( $CASE == failure && $commit == "$HEAD_SHA" ) ]] ||
   { [[ $CASE == moved && $commit != "$HEAD_SHA" ]] && git cat-file -e "$commit:change" 2>/dev/null; }; then
    printf '{"project":"sample_project","commit":"%s","tree":"%s","task_id":42,"job_id":"sample_project-gate_check-abc","attempt":1,"junit_path":null,"verified":false,"outcome":"failure","lock_sha256":"%s"}\n' "$commit" "$tree" "$lock"
    exit 4
fi
if [[ $CASE == mismatch && $commit != "$HEAD_SHA" ]]; then commit=$HEAD_SHA; fi
printf '{"project":"sample_project","commit":"%s","tree":"%s","task_id":42,"job_id":"sample_project-gate_check-abc","attempt":1,"junit_path":null,"verified":true,"outcome":"success","digest":"sha256:%s","signature":"synthetic","lock_sha256":"%s"}\n' "$commit" "$tree" "$digest" "$lock"
"#;

const GH: &str = r#"#!/usr/bin/env bash
set -euo pipefail
pull() {
    local head=$HEAD_SHA draft=false number=${1:-17}
    if [[ $number == 18 ]]; then
        head=$OTHER
        if [[ $CASE == moved && -s $LAB/checks ]]; then head=$NEW_HEAD; fi
    fi
    if [[ $CASE == changed && -s $LAB/checks ]]; then head=$NEW_HEAD; fi
    if [[ $CASE == draft ]]; then draft=true; fi
    printf '{"number":%s,"state":"open","draft":%s,"mergeable":true,"title":"Edit","base":{"ref":"master"},"head":{"sha":"%s","repo":{"full_name":"owner/sample-project"}}}' "$number" "$draft" "$head"
}
case "$1 $2" in
    'pr close')
        if [[ $CASE == close-error ]]; then echo 'closure failed' >&2; exit 1; fi
        echo "closed $3" >> "$LAB/writes" ;;
    'pr comment')
        [[ $3 == 17 && $6 == --body ]]
        printf '%s\n' "$7" >> "$LAB/writes" ;;
    'repo view') printf 'owner/sample-project\tmaster\n' ;;
    'api --paginate')
        case "$4" in
            */issues/17/comments\?*)
                if [[ -s $LAB/writes ]]; then
                    printf '[[{"body":"%s"}]]\n' "$(head -1 "$LAB/writes")"
                else
                    echo '[[]]'
                fi ;;
            */issues/18/comments\?*) echo '[[]]' ;;
            */pulls\?*)
                if [[ -n $OTHER ]]; then
                    printf '[[%s,%s]]\n' "$(pull)" "$(pull 18)"
                else
                    printf '[[%s]]\n' "$(pull)"
                fi ;;
            *) exit 2 ;;
        esac ;;
    'api repos/owner/sample-project/pulls/17') pull ;;
    'api repos/owner/sample-project/pulls/18') pull 18 ;;
    'api repos/owner/sample-project/branches/master/protection/required_status_checks')
        echo '{"contexts":["local-check"]}' ;;
    'api --method')
        echo "$*" >> "$LAB/writes"
        if [[ $3 == POST ]]; then
            [[ $4 == repos/owner/sample-project/statuses/* && $6 == state=success && $8 == context=local-check ]]
            description=${10}
            printf '{"context":"local-check","state":"success","description":"%s"}\n' "${description#description=}"
        else
            [[ $3 == PUT && $4 == repos/owner/sample-project/pulls/17/merge && $6 == merge_method=squash && $8 == "sha=$HEAD_SHA" ]]
            cd "$LAB/publisher"
            git merge --squash "$HEAD_SHA" >&2
            git commit -qm 'Merged change'
            git push -q origin master
            printf '{"merged":true,"sha":"%s"}\n' "$(git rev-parse HEAD)"
        fi ;;
    'api repos/owner/sample-project/git/commits/'*)
        printf '{"tree":{"sha":"%s"}}\n' "$(git -C "$LAB/publisher" rev-parse "${2##*/}^{tree}")" ;;
    *) echo "unexpected gh $*" >&2; exit 2 ;;
esac
"#;

fn isolated(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.org")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.org");
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        cmd.env("LD_LIBRARY_PATH", path);
    }
    cmd
}

fn git(dir: &Path, args: &[&str]) -> String {
    let result = isolated("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

fn exercise(case: &str) {
    let dir = tempfile::tempdir().unwrap();
    let lab = dir.path().canonicalize().unwrap();
    for (name, source) in [("gh", GH), ("agentctl", AGENTCTL)] {
        let file = lab.join(name);
        fs::write(&file, source).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = env::join_paths(
        std::iter::once(lab.clone()).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let publisher_path = lab.join("publisher");
    let publisher = publisher_path.as_path();
    let origin_path = lab.join("origin.git");
    let origin = origin_path.as_path();
    let controller = lab.join("controller");
    git(
        &lab,
        &["init", "--bare", "-q", "-b", "master", "origin.git"],
    );
    git(&lab, &["clone", "-q", "origin.git", "publisher"]);

    fs::write(publisher.join("flake.lock"), "{}\n").unwrap();
    git(publisher, &["add", "flake.lock"]);
    git(publisher, &["commit", "-qm", "Initial"]);
    git(publisher, &["checkout", "-qb", "change"]);
    fs::write(publisher.join("change"), "proposed").unwrap();
    git(publisher, &["add", "change"]);
    git(publisher, &["commit", "-qm", "Proposed"]);
    let head = git(publisher, &["rev-parse", "HEAD"]);
    git(
        publisher,
        &["commit", "--allow-empty", "-qm", "Same tree, new head"],
    );
    let replacement = git(publisher, &["rev-parse", "HEAD"]);
    git(publisher, &["checkout", "-q", "master"]);
    fs::write(publisher.join("base"), "independent").unwrap();
    git(publisher, &["add", "base"]);
    git(publisher, &["commit", "-qm", "Advance master"]);
    git(publisher, &["push", "-q", "origin", "master", "change"]);
    let base = git(publisher, &["rev-parse", "master"]);
    let mut other = String::new();
    if matches!(
        case,
        "atomic" | "refused" | "moved" | "close-error" | "unavailable"
    ) {
        git(publisher, &["checkout", "-qb", "second"]);
        fs::write(publisher.join("extra"), "second change").unwrap();
        git(publisher, &["add", "extra"]);
        git(publisher, &["commit", "-qm", "Independent edit"]);
        git(publisher, &["push", "-q", "origin", "second"]);
        other = git(publisher, &["rev-parse", "HEAD"]);
        let hook = origin.join("hooks/update");
        fs::write(
            &hook,
            r#"#!/usr/bin/env bash
if [[ $1 == refs/heads/master ]]; then
    echo "$2 $3" >> ../updates
    if [[ -f ../refuse ]]; then exit 1; fi
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
        if case == "refused" {
            fs::write(lab.join("refuse"), "").unwrap();
        }
    }
    git(&lab, &["clone", "-q", "origin.git", "controller"]);
    fs::write(controller.join("change"), "uncommitted").unwrap();
    let args = if case == "draft" {
        ["--verify", "17"]
    } else {
        ["--queue", "--once"]
    };
    let result = isolated(env::current_exe().unwrap())
        .args(["--exact", "invoke_land", "--nocapture"])
        .current_dir(&controller)
        .env("HOME", &lab)
        .env("LAB", &lab)
        .env("CASE", case)
        .env("PATH", path)
        .env("HEAD_SHA", &head)
        .env("NEW_HEAD", replacement)
        .env("OTHER", &other)
        .env("DEVKIT_TEST_LAND_ARGS", args.join(" "))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    let writes = fs::read_to_string(lab.join("writes")).unwrap_or_default();
    let tip = git(origin, &["rev-parse", "master"]);
    assert_eq!(
        fs::read_to_string(controller.join("change")).unwrap(),
        "uncommitted"
    );
    let checks = fs::read_to_string(lab.join("checks")).unwrap_or_else(|_| panic!("{stderr}"));
    if !other.is_empty() {
        let updates = fs::read_to_string(lab.join("updates")).unwrap_or_default();
        if case == "unavailable" {
            assert!(!result.status.success());
            assert!(stderr.contains("host unavailable"), "{stderr}");
            assert!(writes.is_empty());
            assert_eq!(tip, base);
            return;
        }
        if case == "moved" {
            assert!(!result.status.success());
            assert!(stderr.contains("heads changed"), "{stderr}");
            assert!(
                writes.starts_with(&format!("<!-- land-queue sent back {head} -->")),
                "{writes}"
            );
            assert!(writes.contains("cargo xtask reproduce 42/sample_project-gate_check-abc"));
            assert!(updates.is_empty());
            assert_eq!(tip, base);
            assert_eq!(checks.lines().filter(|l| l.starts_with(&head)).count(), 1);
            return;
        }
        assert_eq!(updates.lines().count(), 1, "{stderr} {writes}");
        let staged = updates.split_whitespace().nth(1).unwrap();
        assert!(
            checks
                .lines()
                .any(|l| l.split_whitespace().next() == Some(staged))
        );
        for commit in [&head, &other, staged] {
            assert!(writes.contains(&format!("statuses/{commit} ")), "{writes}");
        }
        assert!(git(origin, &["for-each-ref", "refs/heads/land-checked-*"]).is_empty());
        if case == "refused" {
            assert!(!result.status.success());
            assert_eq!(tip, base);
            assert!(!writes.contains("closed"));
            return;
        }
        assert_eq!(tip, staged);
        assert_eq!(git(origin, &["rev-parse", "master~2"]), base);
        assert_eq!(git(origin, &["show", "master:extra"]), "second change");
        assert_eq!(git(origin, &["show", "master:change"]), "proposed");
        if case == "close-error" {
            assert!(!result.status.success());
            assert!(stderr.contains("closure failed"), "{stderr}");
        } else {
            assert!(result.status.success(), "{stderr}");
            assert!(writes.ends_with("closed 17\nclosed 18\n"), "{writes}");
        }
        return;
    }
    let mut checks = checks
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>());
    let source = checks.next().unwrap();
    if matches!(case, "failure" | "broken") {
        assert_eq!(source[0], head);
        assert_eq!(checks.next().unwrap()[0], base);
        if case == "broken" {
            assert!(!result.status.success());
            assert!(stderr.contains("also failed"), "{stderr}");
            assert!(writes.is_empty(), "{writes}");
            assert_eq!(tip, base);
            return;
        }
        assert!(result.status.success(), "{stderr}");
        assert!(checks.next().is_none());
        assert_eq!(base, tip);
        assert_eq!(
            writes,
            format!(
                "<!-- land-queue sent back {head} -->\nLocal check job 42/sample_project-gate_check-abc failed. Base `{base}`.\n\nReproduce with `cargo xtask reproduce 42/sample_project-gate_check-abc`. Push a new head to requeue.\n"
            )
        );
        return;
    }
    let staged = checks.next().unwrap_or_else(|| panic!("{stderr}"));
    assert_eq!(source[0], head);
    assert_ne!(source[1], staged[1]);
    assert!(checks.next().is_none());
    if case == "mismatch" || case == "changed" {
        assert!(!result.status.success());
        let reason = if case == "mismatch" {
            "gate did not check"
        } else {
            "heads changed"
        };
        assert!(stderr.contains(reason), "{stderr}");
        assert!(writes.is_empty(), "{writes}");
        assert_eq!(tip, base);
        return;
    }
    assert!(result.status.success(), "{stderr}");
    let mut events = writes.lines();
    let status = events.next().unwrap();
    assert!(status.contains(&format!("statuses/{head}")));
    assert!(status.contains(&format!("sha256:{}", source[2])));
    if case == "draft" {
        assert_eq!(tip, base);
    } else {
        assert!(
            events
                .next()
                .unwrap()
                .contains("PUT repos/owner/sample-project/pulls/17/merge")
        );

        assert_eq!(git(origin, &["rev-parse", "master^"]), base);
        assert_eq!(git(origin, &["rev-parse", "master^{tree}"]), staged[1]);
        assert_eq!(git(origin, &["show", "master:change"]), "proposed");
        assert_eq!(git(origin, &["show", "master:base"]), "independent");
    }
    assert!(events.next().is_none(), "{writes}");
}

#[test]
fn invoke_land() {
    if let Ok(args) = env::var("DEVKIT_TEST_LAND_ARGS") {
        let args = args
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if env::var("CASE").unwrap() == "failure" {
            // The next cycle must recognize the comment from the failed cycle.
            assert!(devkit::land::run(&args).is_err());
        }
        devkit::land::run(&args).unwrap();
    }
}

#[test]
fn verify_qualifies_a_draft_without_merging() {
    exercise("draft");
}

#[test]
fn queue_merges_the_tested_tree_with_an_independent_base_change() {
    exercise("queue");
}

#[test]
fn a_result_naming_another_commit_blocks_publication_and_merge() {
    exercise("mismatch");
}

#[test]
fn a_new_head_with_identical_content_needs_new_evidence() {
    exercise("changed");
}

#[test]
fn a_failure_posts_the_exact_job_once_and_waits_for_a_new_head() {
    exercise("failure");
}

#[test]
fn two_requests_advance_master_once_to_the_checked_commit() {
    exercise("atomic");
}

#[test]
fn refusing_the_atomic_update_leaves_both_changes_unmerged() {
    exercise("refused");
}

#[test]
fn a_changed_peer_does_not_hide_a_failed_single() {
    exercise("moved");
}

#[test]
fn a_broken_base_does_not_send_changes_back() {
    exercise("broken");
}

#[test]
fn an_error_after_publication_stops_the_controller() {
    exercise("close-error");
}

#[test]
fn a_host_error_stops_publication_of_the_batch() {
    exercise("unavailable");
}
