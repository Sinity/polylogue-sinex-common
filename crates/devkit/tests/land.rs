//! Exercise the landing command against a real, disposable Git remote.
//! Only the two external services are replaced. The publisher performs its
//! own squashes in a separate checkout, independent of the batch builder.
#![cfg(feature = "cli")]

use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const AGENTCTL: &str = r#"#!/usr/bin/env bash
set -euo pipefail
interrupt() {
    if [[ $CASE == restart-$1 && ! -f $LAB/interrupted ]]; then
        touch "$LAB/interrupted"
        kill -KILL "$PPID"
        exit 1
    fi
}
if [[ "$1 $2" == 'job start' ]]; then
    [[ "$3 $4 $5 $6 $7 $8 $9" == "--project $PWD --snapshot --wait --json exec --" ]]
    [[ "${11} ${12} ${13}" == "land --prefixes $PWD" ]]
    verdict=${15}
    parent=${16}
    shift 16
    if [[ $CASE == interrupted && ! -f $LAB/retried ]]; then
        touch "$LAB/retried"
        echo '{"operation":"exec","terminal":true,"phase":"cancelled","exit_code":130,"task_id":41,"job_id":"interrupted-job"}'
        exit 4
    fi
    index=0 unchecked=
    interrupt prefix
    for sha in "$@"; do
        [[ $(git rev-parse "$sha^") == "$parent" ]]
        git rev-parse "$sha^{tree}" >> "$LAB/prefixes"
        if [[ $CASE == broken-base ]]; then unchecked=$index; fi
        if [[ $CASE == masked || $CASE == unbuilt ]] || { [[ $CASE == late-prefix ]] && git cat-file -e "$sha:extra" 2>/dev/null; }; then
            compiler=true
            if [[ $CASE == unbuilt ]]; then compiler=false; fi
            printf '{"unchecked":[],"rejected":{"index":%s,"compiler":%s}}' "$index" "$compiler" > "$verdict"
            echo '{"operation":"exec","terminal":true,"phase":"succeeded","exit_code":0,"task_id":43,"job_id":"prefix-job"}'
            exit
        fi
        index=$((index+1))
        parent=$sha
    done
    if [[ $CASE != no-verdict ]]; then
        printf '{"unchecked":[%s],"rejected":null}' "$unchecked" > "$verdict"
    fi
    echo '{"operation":"exec","terminal":true,"phase":"succeeded","exit_code":0,"task_id":43,"job_id":"prefix-job"}'
    exit
fi
if [[ "$1 $2" == 'job logs' && $CASE == no-* ]]; then
    [[ $CASE == no-check || "$3 $4 $5" == '43 --job-id prefix-job' ]]
    [[ $CASE == no-verdict || "$3 $4 $5" == '42 --job-id sample_project-gate_check-abc' ]]
    echo '{"available":true,"text":"waiting\nnot started: a build has held the compile turn for 121 minutes\n\n"}'
    exit
fi
if [[ "$1 $2" == 'job logs' ]]; then
    [[ "$3 $4 $5" == '42 --job-id sample_project-gate_check-abc' ]]
    echo '{"available":true,"offset":0,"text":"private diagnostic","next_offset":null}'
    exit
fi
[[ "$1 $2 $3" == 'gate check --project' && "$4" == "$PWD" && "$5" == --commit && "$7" == --base && "$9" == --json ]]
git cat-file -e "$8^{commit}"
commit=$6
base=$(git merge-base "$commit" "$8")
tree=$(git rev-parse "$commit^{tree}")
lock=$(git show "$commit:flake.lock" | sha256sum | cut -d' ' -f1)
digest=$(printf '%s' "$commit" | sha256sum | cut -d' ' -f1)
echo "$commit $tree $digest" >> "$LAB/checks"
interrupt check
if [[ $CASE == unavailable ]]; then
    echo '{"error":"host unavailable"}'
    exit 1
fi
if [[ $CASE == no-check ]]; then
    printf '{"base":"%s","project":"sample_project","commit":"%s","tree":"%s","task_id":42,"job_id":"sample_project-gate_check-abc","verified":false,"outcome":"incomplete"}\n' "$base" "$commit" "$tree"
    exit 4
fi
if [[ $CASE == stale ]]; then base=$NEW_HEAD; fi
if [[ $CASE == failure ]] ||
   { [[ $CASE == four ]] && git cat-file -e "$commit:fourth" 2>/dev/null; } ||
   { [[ $CASE == interaction ]] && git cat-file -e "$commit:extra" 2>/dev/null && git cat-file -e "$commit:change" 2>/dev/null; } ||
   { [[ $CASE == moved || $CASE == badfirst ]] && git cat-file -e "$commit:change" 2>/dev/null; }; then
    printf '{"base":"%s","project":"sample_project","commit":"%s","tree":"%s","task_id":42,"job_id":"sample_project-gate_check-abc","attempt":1,"junit_path":null,"verified":false,"outcome":"failure","lock_sha256":"%s"}\n' "$base" "$commit" "$tree" "$lock"
    exit 4
fi
if [[ $CASE == mismatch && $commit != "$HEAD_SHA" ]]; then commit=$HEAD_SHA; fi
printf '{"base":"%s","project":"sample_project","commit":"%s","tree":"%s","task_id":42,"job_id":"sample_project-gate_check-abc","attempt":1,"junit_path":null,"verified":true,"outcome":"success","digest":"sha256:%s","signature":"synthetic","lock_sha256":"%s"}\n' "$base" "$commit" "$tree" "$digest" "$lock"
"#;

const GH: &str = r#"#!/usr/bin/env bash
set -euo pipefail
interrupt() {
    if [[ $CASE == restart-$1 && ! -f $LAB/interrupted ]]; then
        touch "$LAB/interrupted"
        kill -KILL "$PPID"
        exit 1
    fi
}
head() {
    case "$1" in
        17) if [[ $CASE == changed && -s $LAB/checks || $CASE == other-head && -f $LAB/merged-17 ]]; then echo "$NEW_HEAD"; else echo "$HEAD_SHA"; fi ;;
        18)
            if [[ $CASE == moved && -s $LAB/checks ]] || [[ $CASE == peer && -f $LAB/merged-17 ]]; then
                echo "$NEW_HEAD"
            else
                echo "$OTHER"
            fi ;;
        19) echo "$THIRD" ;;
        20) echo "$FOURTH" ;;
    esac
}
pull() {
    local number=$1 draft=false state=open merged=false sha=null
    if [[ $CASE == draft ]]; then draft=true; fi
    if [[ -f $LAB/merged-$number ]]; then
        state=closed merged=true sha="\"$(cat "$LAB/merged-$number")\""
    fi
    local title='Edit source' auto=null
    if [[ $CASE == auto ]]; then auto='{}'; fi
    if [[ ( $CASE == closed || $CASE == gone ) && -f $LAB/late ]]; then state=closed; fi
    if [[ $CASE == single-word ]]; then title=Edit; fi
    if [[ $CASE == bare ]]; then title='#123'; fi
    printf '{"auto_merge":%s,"user":{"login":"submitter"},"merged_by":{"login":"forge"},"merged_at":"2000-01-01T04:00:00+04:00","number":%s,"state":"%s","merged":%s,"merge_commit_sha":%s,"draft":%s,"mergeable":true,"title":"%s","base":{"ref":"master"},"head":{"sha":"%s","repo":{"full_name":"owner/sample-project"}}}' "$auto" "$number" "$state" "$merged" "$sha" "$draft" "$title" "$(head "$number")"
}
case "$1 $2" in
    'pr comment')
        [[ $6 == --body ]]
        echo "$3" >> "$LAB/comments"
        printf '%s\n' "$7" >> "$LAB/writes" ;;
    'repo view') printf 'owner/sample-project\t%s\n' "$(git -C "$LAB/origin.git" symbolic-ref --short HEAD)" ;;
    'api --paginate')
        case "$4" in
            */reviews\?*) interrupt reviews; echo '[[{"user":{"login":"reader"},"state":"APPROVED"}]]' ;;
            */issues/17/comments\?*)
                if [[ -s $LAB/writes ]]; then
                    printf '[[{"body":"%s"}]]\n' "$(command head -1 "$LAB/writes")"
                else
                    echo '[[]]'
                fi ;;
            */issues/*/comments\?*) echo '[[]]' ;;
            */pulls\?*)
                if [[ $CASE == transient && ! -e $LAB/retried ]]; then
                    touch "$LAB/retried"
                    echo 'error connecting to api.github.com' >&2
                    exit 1
                fi
                if [[ $CASE == controllers && ! -e $LAB/second ]]; then
                    git clone -q "$LAB/origin.git" "$LAB/second"
                    (cd "$LAB/second" && ! "$TEST_BIN" --exact invoke_land --nocapture >"$LAB/blocked" 2>&1)
                    grep -q 'landing queue lock' "$LAB/blocked"
                fi
                if [[ $CASE == renamed-idle ]]; then
                    if [[ $(git -C "$LAB/origin.git" symbolic-ref --short HEAD) == main ]]; then
                        echo 'rescanned' >&2
                        exit 1
                    fi
                    git -C "$LAB/origin.git" branch -m master main
                    echo '[[]]'
                    exit
                fi
                if [[ $CASE == next-change ]]; then
                    if [[ -f $LAB/merged-18 ]]; then
                        echo 'rescanned' >&2
                        exit 1
                    fi
                    # The second change is submitted once the first is set aside.
                    if [[ -s $LAB/comments ]]; then printf '[[%s]]\n' "$(pull 18)"; else printf '[[%s]]\n' "$(pull 17)"; fi
                    exit
                fi
                if [[ $CASE == set-aside && -s $LAB/comments || $CASE == rescan && -s $LAB/writes || $CASE == restage && -f $LAB/merged-18 ]]; then
                    echo 'rescanned' >&2
                    exit 1
                fi
                if [[ $CASE == four || $CASE == late-prefix ]]; then
                    printf '[[%s,%s,%s,%s]]\n' "$(pull 17)" "$(pull 18)" "$(pull 19)" "$(pull 20)"
                elif [[ -n $OTHER ]]; then
                    printf '[[%s,%s]]\n' "$(pull 17)" "$(pull 18)"
                else
                    printf '[[%s]]\n' "$(pull 17)"
                fi ;;
            *) exit 2 ;;
        esac ;;
    'api repos/owner/sample-project/pulls/'*)
        if [[ $2 == */17 && -f $LAB/merged-17 && ( $CASE == delayed || $CASE == restart-delayed ) ]]; then
            if [[ ! -e $LAB/stale ]]; then
                touch "$LAB/stale"
                echo '{"merged":false}'
                exit
            fi
            interrupt delayed
        fi
        if [[ $CASE == gone && -f $LAB/late ]]; then
            echo 'gh: Not Found (HTTP 404)' >&2
            exit 1
        fi
        if [[ $2 == */18 && -f $LAB/merged-17 ]]; then interrupt next; fi; pull "${2##*/}" ;;
    'api repos/owner/sample-project/branches/master/protection/required_status_checks')
        echo '{"contexts":["local-check"]}' ;;
    'api --method')
        echo "$*" >> "$LAB/writes"
        if [[ $3 == POST ]]; then
            if [[ $6 == state=pending ]]; then
                echo '{"state":"pending"}'
                exit
            fi
            [[ $4 == repos/owner/sample-project/statuses/* && $6 == state=success && $8 == context=local-check ]]
            description=${10}
            if [[ $CASE == push && ! -f $LAB/pushed ]]; then
                touch "$LAB/pushed"
                git -C "$LAB/publisher" checkout -q master
                git -C "$LAB/publisher" commit -qm Intervening --allow-empty
                git -C "$LAB/publisher" push -q origin master
            fi
            printf '%s' "${description#description=}" > "$LAB/status"
            interrupt status
            if [[ $CASE == lost-status || $CASE == wrong-status ]]; then
                exit 1
            fi
            printf '{"context":"local-check","state":"success","description":"%s"}\n' "${description#description=}"
        else
            number=${4#repos/owner/sample-project/pulls/}
            number=${number%/merge}
            [[ $3 == PUT && $4 == */merge && $6 == merge_method=squash && $8 == "sha=$(head "$number")" ]]
            interrupt intent
            if [[ ( $CASE == set-aside || $CASE == next-change ) && $number == 17 ]]; then
                echo 'gh: Pull Request is not mergeable (HTTP 405)' >&2
                exit 1
            fi
            if [[ $CASE == base-modified ]]; then
                echo 'gh: Base branch was modified. Review and try the merge again. (HTTP 405)' >&2
                exit 1
            fi
            if [[ $CASE == refused || $CASE == stop || $CASE == late-refused && -f $LAB/late ]]; then
                echo 'gh: Changes must be made through the merge queue (HTTP 405)' >&2
                exit 1
            fi
            if [[ ( $CASE == recomputing || $CASE == restage || $CASE == next-change ) && $number == 18 && ! -e $LAB/retried ]]; then
                touch "$LAB/retried"
                echo 'gh: Base branch was modified. Review and try the merge again. (HTTP 405)' >&2
                exit 1
            fi
            cd "$LAB/publisher"
            git checkout -q master
            if [[ $CASE == race && $number == 17 ]]; then
                git commit --allow-empty -qm Intervening
                git push -q origin master
            fi
            git merge --squash "${8#sha=}" >&2
            [[ ${10} == "commit_title=Edit source (#$number)" ]]
            git commit -qm "${10#commit_title=}" -m "Co-authored-by: Peer <peer@example.org>"
            if [[ $CASE == late-* || $CASE == renamed || $CASE == other-head || $CASE == closed || $CASE == gone ]]; then
                git rev-parse HEAD > "$LAB/late"
                echo 'gh: Bad Gateway (HTTP 502)' >&2
                exit 1
            fi
            git push -q origin master
            git rev-parse HEAD > "$LAB/merged-$number"
            interrupt accepted
            if [[ $CASE == lost-merge || $CASE == delayed || $CASE == restart-delayed ]]; then exit 1; fi
            if [[ $CASE == wrong-sha ]]; then printf '{"merged":true,"sha":"%s"}' "$NEW_HEAD"; exit; fi
            printf '{"merged":true,"sha":"%s"}\n' "$(git rev-parse HEAD)"
        fi ;;
    'api repos/owner/sample-project/commits/'*/status)
        sha=${2%/status}
        if [[ $CASE == delayed-status && -f $LAB/merged-17 && ! -f $LAB/missed-status ]]; then
            touch "$LAB/missed-status"
            printf '{"sha":"%s","statuses":[]}' "${sha##*/}"
            exit
        fi
        description=$(cat "$LAB/status")
        if [[ $CASE == wrong-status ]]; then description=unrelated; fi
        if [[ $CASE == stale-order ]]; then description="${description%% *} old-order"; fi
        printf '{"sha":"%s","statuses":[{"context":"local-check","state":"success","description":"%s"}]}' "${sha##*/}" "$description" ;;
    'api repos/owner/sample-project/git/commits/'*)
        interrupt commit
        sha=${2##*/}
        cd "$LAB/publisher"
        tree=$(git rev-parse "$sha^{tree}")
        parent=$(git rev-parse "$sha^")
        if [[ $CASE == tree ]]; then tree=$NEW_HEAD; fi
        if [[ $CASE == parent ]]; then parent=$NEW_HEAD; fi
        trailer='Co-authored-by: Peer <peer@example.org>'
        if [[ $CASE == lost-coauthor ]]; then trailer=''; fi
        printf '{"sha":"%s","message":"%s\\n\\n%s","author":{"name":"Fixture"},"committer":{"name":"Forge"},"verification":{"verified":true,"reason":"valid"},"tree":{"sha":"%s"},"parents":[{"sha":"%s"}]}' "$sha" "$(git show -s --format=%s "$sha")" "$trailer" "$tree" "$parent" ;;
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
        .env("GIT_AUTHOR_DATE", "2001-02-03T04:05:06+05:30")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.org")
        .env("GIT_COMMITTER_NAME", "Integrator")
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

/// The pull requests of the merge requests in `writes`, in order.
fn merged(writes: &str) -> Vec<&str> {
    writes
        .lines()
        .filter_map(|line| line.split_once("--method PUT repos/owner/sample-project/pulls/"))
        .filter_map(|(_, rest)| rest.split_once("/merge"))
        .map(|(number, _)| number)
        .collect()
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
    git(publisher, &["add", "."]);
    git(publisher, &["commit", "-qm", "Initial"]);
    git(publisher, &["checkout", "-qb", "change"]);
    let first = if case == "prose-first" {
        "README.md"
    } else {
        "change"
    };
    fs::write(publisher.join(first), "proposed").unwrap();
    git(publisher, &["add", first]);
    git(
        publisher,
        &[
            "commit",
            "-qm",
            "Proposed\n\nCo-authored-by: Peer <peer@example.org>",
        ],
    );
    let head = git(publisher, &["rev-parse", "HEAD"]);
    git(
        publisher,
        &["commit", "--allow-empty", "-qm", "Same tree, new head"],
    );
    let replacement = git(publisher, &["rev-parse", "HEAD"]);
    git(publisher, &["checkout", "-q", "master"]);
    if !matches!(case, "fresh" | "lost-merge") {
        fs::write(publisher.join("base"), "independent").unwrap();
        git(publisher, &["add", "base"]);
        git(publisher, &["commit", "-qm", "Advance master"]);
    }
    git(publisher, &["push", "-q", "origin", "master", "change"]);
    let base = git(publisher, &["rev-parse", "master"]);
    let mut other = String::new();
    if case.starts_with("restart-")
        || matches!(
            case,
            "ordered"
                | "delayed-status"
                | "prose-first"
                | "prose-last"
                | "masked"
                | "late-prefix"
                | "tree"
                | "parent"
                | "race"
                | "wrong-sha"
                | "recomputing"
                | "restage"
                | "interrupted"
                | "peer"
                | "refused"
                | "stop"
                | "set-aside"
                | "broken-base"
                | "unbuilt"
                | "no-verdict"
                | "next-change"
                | "moved"
                | "unavailable"
                | "interaction"
                | "badfirst"
                | "four"
        )
    {
        if case == "badfirst" {
            git(publisher, &["checkout", "-qb", "second", "master^"]);
        } else {
            git(publisher, &["checkout", "-qb", "second"]);
        }
        let second = if case == "prose-last" {
            "README.md"
        } else {
            "extra"
        };
        fs::write(publisher.join(second), "second change").unwrap();
        git(publisher, &["add", second]);
        git(publisher, &["commit", "-qm", "Independent edit"]);
        git(publisher, &["push", "-q", "origin", "second"]);
        other = git(publisher, &["rev-parse", "HEAD"]);
    }
    let add_branch = |name: &str| {
        if !matches!(case, "four" | "late-prefix") {
            return String::new();
        }
        git(publisher, &["checkout", "-qb", name, "master"]);
        fs::write(publisher.join(name), name).unwrap();
        git(publisher, &["add", name]);
        git(publisher, &["commit", "-qm", name]);
        git(publisher, &["push", "-q", "origin", name]);
        git(publisher, &["rev-parse", "HEAD"])
    };
    let third = add_branch("third");
    let fourth = add_branch("fourth");
    git(&lab, &["clone", "-q", "origin.git", "controller"]);
    fs::write(controller.join("change"), "uncommitted").unwrap();
    let args = if case == "draft" {
        ["--verify", "17"]
    } else if matches!(
        case,
        "rescan"
            | "restage"
            | "stop"
            | "set-aside"
            | "base-modified"
            | "next-change"
            | "renamed-idle"
    ) {
        ["--queue", ""]
    } else {
        ["--queue", "--once"]
    };
    let run_with = |args: [&str; 2]| {
        isolated(env::current_exe().unwrap())
            .args(["--exact", "invoke_land", "--nocapture"])
            .current_dir(&controller)
            .env("HOME", &lab)
            .env("LAB", &lab)
            .env("TEST_BIN", env::current_exe().unwrap())
            .env("CASE", case)
            .env("AGENTCTL_JOB_ID", "queue-fixture")
            .env("PATH", &path)
            .env("HEAD_SHA", &head)
            .env("NEW_HEAD", &replacement)
            .env("OTHER", &other)
            .env("THIRD", &third)
            .env("FOURTH", &fourth)
            .env("DEVKIT_TEST_LAND_ARGS", args.join(" "))
            .output()
            .unwrap()
    };
    let run = || run_with(args);
    // The controller of this repository is at work in another clone.
    let queue_lock = (case == "draft").then(|| {
        let state = lab.join(".local/state/devkit");
        fs::create_dir_all(&state).unwrap();
        let name = blake3::hash(b"owner/sample-project");
        let file = fs::File::create(state.join(format!("landing-{name}.lock"))).unwrap();
        file.try_lock().unwrap();
        file
    });
    let result = run();
    let stderr = String::from_utf8_lossy(&result.stderr);
    let writes = fs::read_to_string(lab.join("writes")).unwrap_or_default();
    let tip = git(origin, &["rev-parse", "HEAD"]);
    assert_eq!(
        fs::read_to_string(controller.join("change")).unwrap(),
        "uncommitted"
    );
    if case == "auto" {
        assert!(
            result.status.success() && writes.contains("Disable auto-merge"),
            "{stderr} {writes}"
        );
        assert!(run().status.success());
        assert_eq!(fs::read_to_string(lab.join("comments")).unwrap(), "17\n");
        assert_eq!(tip, base);
        return;
    }
    if matches!(case, "bare" | "single-word") {
        assert!(stderr.contains("descriptive title required"), "{stderr}");
        assert_eq!(tip, base);
        assert!(writes.is_empty());
        return;
    }
    if case == "renamed-idle" {
        assert!(result.status.success(), "{stderr}");
        assert!(
            stderr.contains("the default branch is now main, no longer master"),
            "{stderr}"
        );
        return;
    }
    let checks = fs::read_to_string(lab.join("checks")).unwrap_or_else(|_| panic!("{stderr}"));
    let db = || rusqlite::Connection::open(lab.join(".local/state/devkit/runs.db")).unwrap();
    let receipts = || {
        db().query_row(
            "SELECT count(*) FROM landings WHERE outcome='merged'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let outcomes = || {
        db().prepare("SELECT outcome FROM landings ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    if case.starts_with("restart-") {
        assert!(
            lab.join("interrupted").exists() && !result.status.success(),
            "{case} {stderr}"
        );
        if matches!(case, "restart-status" | "restart-intent") {
            // The attempt was recorded before anything became public.
            let open: Vec<i64> = db()
                .prepare("SELECT number FROM landings WHERE outcome IS NULL")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(open, [17], "{case}");
        }
        let restarted = run();
        assert!(
            restarted.status.success(),
            "{case} {}",
            String::from_utf8_lossy(&restarted.stderr)
        );
        assert_eq!(receipts(), 2, "{case}");
        assert_eq!(git(origin, &["rev-parse", "master~2"]), base);
        let all = fs::read_to_string(lab.join("writes")).unwrap();
        assert_eq!(
            merged(&all).iter().filter(|n| **n == "17").count(),
            if case == "restart-intent" { 2 } else { 1 },
            "{case}"
        );
        assert!(run().status.success());
        assert_eq!(receipts(), 2);
        return;
    }
    match case {
        "stop" => {
            assert!(result.status.success(), "{stderr}");
            assert_eq!(merged(&writes), ["17", "18", "17"]);
            assert!(!lab.join("comments").exists());
            assert_eq!(tip, base);
            return;
        }
        "base-modified" => {
            // Three refusals say nothing against this change.
            assert!(result.status.success(), "{stderr}");
            assert_eq!(merged(&writes), ["17", "17", "17"]);
            assert!(!lab.join("comments").exists() && !writes.contains("sent back"));
            assert_eq!(tip, base);
            return;
        }
        "next-change" => {
            // The refusals of the first change do not count against the second.
            assert!(result.status.success(), "{stderr}");
            assert_eq!(merged(&writes), ["17", "17", "17", "18", "18"]);
            assert_eq!(fs::read_to_string(lab.join("comments")).unwrap(), "17\n");
            assert_eq!(receipts(), 1);
            return;
        }
        "no-check" | "no-verdict" => {
            assert!(!result.status.success());
            assert!(stderr.contains("interrupted twice"), "{stderr}");
            // The host's own reason, so nobody has to look for the job.
            let why = ": not started: a build has held the compile turn for 121 minutes";
            assert!(stderr.contains(why), "{stderr}");
            assert!(writes.is_empty(), "{writes}");
            assert_eq!(tip, base);
            return;
        }
        "gone" => {
            // Every later look at this pull request fails.
            assert!(!result.status.success(), "{stderr}");
            assert!(run().status.success());
            assert_eq!(outcomes(), [None]);
            let week = 7 * 24 * 60 * 60 * 1000;
            db().execute("UPDATE landings SET started_ms=started_ms-?", [week])
                .unwrap();
            assert!(run().status.success());
            assert_eq!(outcomes(), [Some("not landed".to_owned())]);
            let observation: String = db()
                .query_row("SELECT observation FROM landings", [], |r| r.get(0))
                .unwrap();
            assert!(
                observation.contains("seven days") && observation.contains("404"),
                "{observation}"
            );
            return;
        }
        "set-aside" => {
            assert!(result.status.success(), "{stderr}");
            assert_eq!(merged(&writes), ["17", "18", "17", "17"]);
            assert_eq!(fs::read_to_string(lab.join("comments")).unwrap(), "17\n");
            assert!(
                writes.contains(&format!("sent back {head}"))
                    && writes.contains("refused to merge this change 3 times")
                    && writes.contains("not mergeable"),
                "{writes}"
            );
            assert_eq!(receipts(), 1);
            assert_eq!(git(origin, &["rev-parse", "master^"]), base);
            return;
        }
        "closed" => {
            assert!(
                !result.status.success() && stderr.contains("502"),
                "{stderr}"
            );
            assert!(run().status.success());
            assert_eq!(outcomes(), [Some("not landed".to_owned())]);
            assert_eq!(merged(&writes), ["17"]);
            return;
        }
        "late-refused" => {
            // GitHub answers nothing useful, then refuses, then turns out to
            // have accepted the first request.
            assert!(
                !result.status.success() && stderr.contains("502"),
                "{stderr}"
            );
            let second = run();
            assert!(!second.status.success());
            assert!(String::from_utf8_lossy(&second.stderr).contains("merge queue"));
            assert_eq!(outcomes(), [None, None]);
            git(publisher, &["push", "-q", "origin", "master"]);
            fs::rename(lab.join("late"), lab.join("merged-17")).unwrap();
            assert!(run().status.success());
            assert_eq!(
                outcomes(),
                [Some("merged".to_owned()), Some("not landed".to_owned())]
            );
            return;
        }
        "late-accept" | "renamed" | "other-head" => {
            assert!(
                !result.status.success() && stderr.contains("502"),
                "{stderr}"
            );
            assert!(writes.contains("state=pending"));
            assert_eq!(outcomes(), [None]);
            git(publisher, &["push", "-q", "origin", "master"]);
            if case == "renamed" {
                git(origin, &["branch", "-m", "master", "main"]);
            }
            fs::rename(lab.join("late"), lab.join("merged-17")).unwrap();
            let next = run();
            assert!(
                next.status.success(),
                "{}",
                String::from_utf8_lossy(&next.stderr)
            );
            let outcome = if case == "other-head" {
                "not landed"
            } else {
                "merged"
            };
            assert_eq!(outcomes(), [Some(outcome.to_owned())]);
            assert_eq!(
                merged(&fs::read_to_string(lab.join("writes")).unwrap()),
                ["17"]
            );
            return;
        }
        "restage" => {
            assert!(result.status.success(), "{stderr}");
            assert_eq!(merged(&writes), ["17", "18", "18"]);
            assert_eq!(checks.lines().count(), 2);
            assert!(stderr.contains("base modified") && writes.contains("state=pending"));
            assert_eq!(receipts(), 2);
            return;
        }
        "masked" | "unbuilt" | "late-prefix" => {
            assert!(
                !result.status.success() && stderr.contains("failed"),
                "{stderr}"
            );
            assert_eq!(checks.lines().count(), 1);
            assert_eq!(
                fs::read_to_string(lab.join("prefixes"))
                    .unwrap()
                    .lines()
                    .count(),
                if case == "late-prefix" { 2 } else { 1 }
            );
            assert!(!writes.contains("statuses/") && writes.contains("type check"));
            assert_eq!(
                writes.contains("could not be built, no compiler error"),
                case == "unbuilt",
                "{writes}"
            );
            assert_eq!(tip, base);
            assert_eq!(
                fs::read_to_string(lab.join("comments")).unwrap().trim(),
                if case == "late-prefix" { "18" } else { "17" }
            );
            if case != "late-prefix" {
                assert!(run().status.success());
                assert_eq!(
                    merged(&fs::read_to_string(lab.join("writes")).unwrap()),
                    ["18"]
                );
                assert_eq!(
                    fs::read_to_string(lab.join("checks"))
                        .unwrap()
                        .lines()
                        .count(),
                    2
                );
            }
            return;
        }
        "prose-first" | "prose-last" => {
            assert!(result.status.success(), "{stderr}");
            assert_eq!(merged(&writes), ["17", "18"]);
            assert_eq!(checks.lines().count(), 1);
            assert!(!lab.join("prefixes").exists());
            assert_eq!(receipts(), 2);
            let basis: String = db()
                .query_row(
                    "SELECT json_extract(intent,'$.scope.prefix_basis') FROM landings
                 WHERE json_extract(intent,'$.scope.position')=0",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let combined = checks.split_whitespace().next().unwrap();
            assert_eq!(
                basis,
                if case == "prose-first" {
                    &base
                } else {
                    combined
                }
            );
            return;
        }
        "push" | "stale" => {
            assert!(
                !result.status.success()
                    && stderr.contains(if case == "push" {
                        "changed after status"
                    } else {
                        "another base"
                    }),
                "{stderr}"
            );
            assert!(merged(&writes).is_empty());
            assert_eq!(receipts(), 0);
            if case == "push" {
                assert!(writes.contains("state=pending"));
            }
            return;
        }
        "tree" | "parent" | "race" | "wrong-sha" => {
            assert!(
                !result.status.success() && stderr.contains("differs from the tested chain"),
                "{stderr}"
            );
            assert_eq!(merged(&writes), ["17"]);
            assert_eq!(
                db().query_row("SELECT outcome FROM landings", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "mismatch"
            );
            return;
        }
        "recomputing" => {
            assert!(
                !result.status.success() && stderr.contains("Base branch was modified"),
                "{stderr}"
            );
            assert_eq!(receipts(), 1);
            assert_eq!(merged(&writes), ["17", "18"]);
            assert!(run().status.success());
            assert_eq!(receipts(), 2);
            assert_eq!(
                merged(&fs::read_to_string(lab.join("writes")).unwrap()),
                ["17", "18", "18"]
            );
            assert_eq!(
                fs::read_to_string(lab.join("checks"))
                    .unwrap()
                    .lines()
                    .count(),
                2
            );
            return;
        }
        _ => {}
    }
    if !other.is_empty() {
        if case == "unavailable" {
            assert_eq!(checks.lines().count(), 1);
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
            assert_eq!(tip, base);
            // Only the combined tree and the unchanged first head need checks.
            assert_eq!(checks.lines().count(), 2);
            assert!(!checks.lines().any(|l| l.starts_with(&head)));
            assert!(!writes.contains("statuses/"));
            return;
        }
        if case == "badfirst" {
            assert!(result.status.success(), "{stderr}");
            assert_eq!(checks.lines().count(), 3);
            assert_eq!(writes.matches("statuses/").count(), 1);
            assert!(
                writes.contains("sent back") && merged(&writes) == ["18"],
                "{writes}"
            );
            assert_eq!(git(origin, &["show", "master:extra"]), "second change");
            assert_eq!(git(origin, &["rev-parse", "master^"]), base);
            return;
        }
        // Each status refers to the combined check and its own position.
        let landed: &[&str] = match case {
            "refused" => &[],
            "interaction" | "peer" => &["17"],
            _ => &["17", "18"],
        };
        let passed: Vec<_> = checks
            .lines()
            .nth(usize::from(matches!(case, "four" | "interaction")))
            .unwrap()
            .split_whitespace()
            .collect();
        assert_eq!(
            checks.lines().count(),
            if matches!(case, "four" | "interaction") {
                2
            } else {
                1
            }
        );
        let statuses: Vec<_> = writes
            .lines()
            .filter(|l| l.contains("state=success"))
            .collect();
        assert!(!writes.contains("sent back"), "{writes}");
        assert!(
            statuses.iter().all(|l| checks
                .lines()
                .any(|c| l.contains(c.split_whitespace().nth(2).unwrap()))),
            "{writes}"
        );
        assert_eq!(
            result.status.success(),
            case != "refused",
            "{stderr} {writes}"
        );
        if case == "refused" {
            assert!(stderr.contains("merge queue"), "{stderr}");
            assert_eq!(merged(&writes), ["17"], "a refusal is not repeated");
            assert_eq!(tip, base);
            return;
        }
        assert_eq!(statuses.len(), landed.len(), "{writes}");
        assert_eq!(merged(&writes), landed);
        assert_eq!(receipts(), landed.len() as i64);
        if case == "broken-base" {
            assert!(stderr.contains("nor does the tree before it"), "{stderr}");
            let checked: Vec<bool> = db()
                .prepare(
                    "SELECT json_extract(intent,'$.scope.prefix_checked') FROM landings
                     ORDER BY number",
                )
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(checked, [false, true]);
        }
        if case == "delayed-status" {
            assert!(lab.join("missed-status").exists());
            assert_eq!(writes.matches("statuses/").count(), 2);
        }
        if case == "ordered" {
            let (intent, observation, recorded): (String, String, i64) = db()
                .query_row(
                    "SELECT intent,observation,recorded_ms FROM landings WHERE number=17",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            let intent: serde_json::Value = serde_json::from_str(&intent).unwrap();
            let actual: serde_json::Value = serde_json::from_str(&observation).unwrap();
            assert_eq!(intent["scope"]["order"][1]["head"], other);
            assert_eq!(
                intent["sources"][0]["coauthors"][0],
                "Peer <peer@example.org>"
            );
            assert_eq!(intent["sources"][0]["name"], "Fixture");
            assert_eq!(intent["controller_job"], "queue-fixture");
            assert_eq!(intent["sources"][0]["committer"]["name"], "Integrator");
            assert_eq!(
                intent["sources"][0]["authored"],
                "2001-02-03T04:05:06+05:30"
            );
            assert_eq!(
                intent["sources"][0]["parents"][0],
                git(origin, &["rev-parse", &format!("{head}^")])
            );
            assert_eq!(actual["title"], "Edit source (#17)");
            assert_eq!(actual["verified"], true);
            assert_eq!(actual["coauthors"][0], "Peer <peer@example.org>");
            assert_eq!(actual["author"]["name"], "Fixture");
            assert_eq!(actual["committer"]["name"], "Forge");
            assert_eq!(actual["submitter"], "submitter");
            assert_eq!(actual["merged_by"], "forge");
            assert_eq!(actual["ref"], actual["sha"]);
            assert!(actual["observed_ms"].as_i64().unwrap() > 1_000_000_000_000);
            assert_eq!(actual["reviews"][0]["login"], "reader");
            assert_eq!(actual["parents"][0]["sha"], base);
            assert_eq!(actual["sha"], git(origin, &["rev-parse", "master^"]));
            assert_eq!(
                actual["tree"],
                git(origin, &["rev-parse", "master^^{tree}"])
            );
            assert_eq!(actual["merged_at"], "2000-01-01T04:00:00+04:00");
            assert!(actual["observed_ms"].as_i64().unwrap() <= recorded);
            assert_eq!(intent["scope"]["prefix_job"], "43/prefix-job");
            assert_eq!(
                fs::read_to_string(lab.join("prefixes")).unwrap().trim(),
                actual["tree"].as_str().unwrap()
            );
            assert!(statuses[0].contains(passed[2]));
            assert_ne!(
                statuses[0].split_whitespace().last(),
                statuses[1].split_whitespace().last()
            );
            assert!(statuses[1].contains(passed[2]));
        }
        let first = format!("master~{}", landed.len());
        assert_eq!(git(origin, &["rev-parse", &first]), base);
        assert_eq!(git(origin, &["show", "master:change"]), "proposed");
        // A member left behind keeps the tested tree from being reached.
        assert_eq!(
            git(origin, &["rev-parse", "master^{tree}"]) == passed[1],
            case != "peer"
        );
        return;
    }
    let mut checks = checks
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>());
    let source = checks.next().unwrap();
    if case == "failure" {
        // The host's merge check already excuses tests that fail at the
        // merge base; the queue checks nothing else before sending back.
        assert_ne!(source[0], head);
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
    assert!(checks.next().is_none());
    if matches!(case, "wrong-status" | "stale-order") {
        assert!(!result.status.success());
        assert!(
            stderr.contains("status publication not confirmed"),
            "{stderr}"
        );
        assert_eq!(writes.lines().count(), 1);
        assert_eq!(tip, base);
        return;
    }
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
    assert!(status.contains(&format!("statuses/{head} ")));
    assert!(status.contains(&format!("sha256:{}", source[2])));
    if case == "lost-coauthor" {
        assert!(stderr.contains("landed without its co-authors"), "{stderr}");
        assert!(stderr.contains("Peer <peer@example.org>"), "{stderr}");
        assert_eq!(receipts(), 1);
    }
    if case == "draft" {
        assert_eq!(source[0], head);
        assert_eq!(tip, base);
        let queue = run_with(["--queue", "--once"]);
        assert!(!queue.status.success());
        assert!(String::from_utf8_lossy(&queue.stderr).contains("landing queue lock"));
        drop(queue_lock);
    } else {
        // A stale change is checked as it would land.
        assert_eq!(source[0] == head, matches!(case, "fresh" | "lost-merge"));
        assert_eq!(merged(events.next().unwrap()), ["17"]);
        assert_eq!(git(origin, &["rev-parse", "master^"]), base);
        assert_eq!(git(origin, &["rev-parse", "master^{tree}"]), source[1]);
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
        if matches!(
            env::var("CASE").unwrap().as_str(),
            "interaction" | "badfirst" | "four"
        ) {
            assert!(devkit::land::run(&args).is_err());
            return;
        }
        if matches!(env::var("CASE").unwrap().as_str(), "stop" | "base-modified") {
            let error = devkit::land::run(&args).unwrap_err();
            assert!(error.contains("three consecutive refused"), "{error}");
            return;
        }
        if matches!(
            env::var("CASE").unwrap().as_str(),
            "rescan" | "restage" | "set-aside" | "next-change" | "renamed-idle"
        ) {
            let start = std::time::Instant::now();
            let error = devkit::land::run(&args).unwrap_err();
            assert!(error.contains("rescanned"), "{error}");
            // Without the minute the queue waits when nothing happened.
            if env::var("CASE").unwrap() != "next-change" {
                assert!(start.elapsed() < std::time::Duration::from_secs(60));
            }
            return;
        }
        if env::var("CASE").unwrap() == "failure" {
            // The next cycle must recognize the comment from the failed cycle.
            assert!(devkit::land::run(&args).is_err());
        }
        devkit::land::run(&args).unwrap();
    }
}

#[test]
fn verify_qualifies_a_draft_while_the_queue_runs_without_merging() {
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
fn a_checked_batch_merges_each_request_in_order() {
    exercise("ordered");
}

#[test]
fn delayed_visibility_of_the_second_status_does_not_repeat_the_gate_or_either_write() {
    exercise("delayed-status");
}

#[test]
fn a_later_refusal_restages_only_the_remainder_on_restart() {
    exercise("recomputing");
}

#[test]
fn a_member_that_changes_midway_waits_for_the_next_cycle() {
    exercise("peer");
}

#[test]
fn a_refused_merge_stops_the_controller() {
    exercise("refused");
}

#[test]
fn a_changed_peer_does_not_hide_a_failed_single() {
    exercise("moved");
}

#[test]
fn a_host_error_stops_publication_of_the_batch() {
    exercise("unavailable");
}

#[test]
fn fresh_single_uses_one_head_check_and_native_squash() {
    exercise("fresh");
}

#[test]
fn interaction_failure_lands_only_the_first_verified_half() {
    exercise("interaction");
}

#[test]
fn failed_single_is_sent_back_and_good_peer_lands() {
    exercise("badfirst");
}

#[test]
fn four_changes_split_into_halves_without_individual_checks() {
    exercise("four");
}

#[test]
fn a_confirmed_advance_rescans_before_the_idle_interval() {
    exercise("rescan");
}

#[test]
fn a_transient_listing_error_does_not_reject_or_recheck_a_candidate() {
    exercise("transient");
}

#[test]
fn a_lost_squash_reply_requires_the_merged_head_and_checked_tree() {
    exercise("lost-merge");
}

#[test]
fn a_lost_status_reply_requires_the_current_signed_digest() {
    exercise("lost-status");
    exercise("wrong-status");
}

#[test]
fn a_passing_group_cannot_hide_a_broken_prefix() {
    exercise("masked");
}
#[test]
fn check_later_prefix_before_the_first_status() {
    exercise("late-prefix");
}
#[test]
fn an_intervening_push_after_status_stops_the_merge() {
    exercise("push");
}
#[test]
fn a_signed_success_for_another_base_is_stale() {
    exercise("stale");
}
#[test]
fn reject_wrong_tree() {
    exercise("tree");
}
#[test]
fn reject_wrong_parent() {
    exercise("parent");
}
#[test]
fn reject_bare_subject() {
    exercise("bare");
    exercise("single-word");
}

#[test]
fn restart_at_each_publication_boundary() {
    for phase in [
        "delayed", "check", "prefix", "status", "intent", "accepted", "commit", "reviews", "next",
    ] {
        exercise(&format!("restart-{phase}"));
    }
}

#[test]
fn the_same_digest_for_another_order_is_insufficient() {
    exercise("stale-order");
}

#[test]
fn a_push_inside_the_merge_is_detected_before_the_next_member() {
    exercise("race");
}
#[test]
fn a_different_reply_sha_stops_the_batch() {
    exercise("wrong-sha");
}

#[test]
fn auto_merge_is_excluded_with_one_notice() {
    exercise("auto");
}
#[test]
fn controllers_in_separate_clones_exclude_each_other() {
    exercise("controllers");
}
#[test]
fn a_delayed_merge_is_confirmed_after_an_open_read() {
    exercise("delayed");
}
#[test]
fn the_long_running_queue_restages_after_refusal() {
    exercise("restage");
}
#[test]
fn a_cancelled_prefix_job_retries_once() {
    exercise("interrupted");
}

#[test]
fn a_merge_after_the_observation_window_updates_the_original_attempt() {
    exercise("late-accept");
}

#[test]
fn a_late_merge_is_recorded_after_a_later_attempt_was_refused() {
    exercise("late-refused");
}

#[test]
fn a_late_merge_is_recorded_after_the_branch_was_renamed() {
    exercise("renamed");
}

#[test]
fn a_late_merge_of_another_head_does_not_stop_the_queue() {
    exercise("other-head");
}

#[test]
fn an_attempt_ends_when_its_request_is_closed() {
    exercise("closed");
}

#[test]
fn three_refused_batches_without_progress_stop_the_queue() {
    exercise("stop");
}

#[test]
fn a_request_refused_three_times_is_set_aside_and_its_peer_lands() {
    exercise("set-aside");
}

#[test]
fn a_modified_base_never_sets_a_change_aside() {
    exercise("base-modified");
}

#[test]
fn refusals_of_a_change_set_aside_do_not_count_against_the_next() {
    exercise("next-change");
}

#[test]
fn an_attempt_ends_after_seven_days_although_its_request_cannot_be_read() {
    exercise("gone");
}

#[test]
fn a_rename_while_the_queue_is_idle_is_reported_and_followed() {
    exercise("renamed-idle");
}

#[test]
fn a_change_that_cannot_be_built_is_set_aside_and_its_peer_lands() {
    exercise("unbuilt");
}

#[test]
fn a_check_that_never_ran_blames_nobody_and_says_why() {
    exercise("no-check");
}

#[test]
fn a_prefix_job_without_a_verdict_was_interrupted() {
    exercise("no-verdict");
}

#[test]
fn a_base_that_does_not_compile_blames_nobody() {
    exercise("broken-base");
}

#[test]
fn a_lost_coauthor_is_reported_without_stopping() {
    exercise("lost-coauthor");
}

#[test]
fn one_code_change_and_prose_need_only_the_combined_gate() {
    exercise("prose-first");
    exercise("prose-last");
}
