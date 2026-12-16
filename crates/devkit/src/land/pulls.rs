//! Head checks decide admission. Only a staging run can authorize the
//! combined tree in a repository that requires both quick and check.
use super::{api, cmd, git, tip};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub(super) struct Pull {
    pub number: u64,
    pub head: String,
    pub title: String,
}

#[derive(Debug, PartialEq)]
enum Admission {
    Blocked(String),
    Waiting,
    Stage,
    Direct(Option<String>),
}

fn json(args: &[&str]) -> Result<Value, String> {
    serde_json::from_str(&cmd("gh", args)?).map_err(|e| e.to_string())
}

fn protection(repo: &str, branch: &str) -> Result<BTreeSet<String>, String> {
    let rules = api(&format!("repos/{repo}/branches/{branch}/protection"))?;
    let contexts = rules["required_status_checks"]["contexts"]
        .as_array()
        .ok_or("cannot read required status checks")?;
    contexts
        .iter()
        .map(|v| {
            v.as_str()
                .map(String::from)
                .ok_or_else(|| "invalid check name".into())
        })
        .collect()
}

fn open(repo: &str) -> Result<Vec<u64>, String> {
    let numbers = cmd(
        "gh",
        &[
            "api",
            "--paginate",
            &format!("repos/{repo}/pulls?state=open&per_page=100"),
            "--jq",
            ".[].number",
        ],
    )?;
    numbers
        .lines()
        .map(|n| {
            n.parse()
                .map_err(|_| format!("invalid pull request number: {n}"))
        })
        .collect()
}

fn graphql(repo: &str, fields: &str) -> Result<Value, String> {
    let (owner, name) = repo.split_once('/').ok_or("expected owner/repository")?;
    let query = format!(
        "query($owner:String!, $name:String!) {{ repository(owner:$owner, name:$name) {{ {fields} }} }}"
    );
    let mut reply = json(&[
        "api",
        "graphql",
        "-f",
        &format!("owner={owner}"),
        "-f",
        &format!("name={name}"),
        "-f",
        &format!("query={query}"),
    ])?;
    Ok(reply["data"]["repository"].take())
}

fn contexts(number: u64, after: &Value) -> String {
    format!(
        r#"contexts(first:100, after:{after}) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        ... on CheckRun {{ name status conclusion startedAt detailsUrl isRequired(pullRequestNumber:{number})
          annotations(first:100) {{ nodes {{ title message }} }} }}
        ... on StatusContext {{ context state createdAt targetUrl isRequired(pullRequestNumber:{number}) }}
      }}
    }}"#
    )
}

// Alias the pull requests in one query so idle queues can share the API
// allowance. Follow extra pages on the same commit, even if the PR moved.
fn read(repo: &str, numbers: &[u64]) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    for group in numbers.chunks(20) {
        let mut fields = String::new();
        for n in group {
            fields.push_str(&format!(r#"p{n}:pullRequest(number:{n}) {{
              number state isDraft isCrossRepository mergeable title createdAt baseRefName headRefOid
              comments(last:30) {{ pageInfo {{ hasPreviousPage }} nodes {{ body }} }}
              commits(last:1) {{ nodes {{ commit {{ oid statusCheckRollup {{ {} }} }} }} }}
            }}"#, contexts(*n, &Value::Null)));
        }
        let mut reply = graphql(repo, &fields)?;
        for n in group {
            let mut row = reply[format!("p{n}")].take();
            if row["number"] != *n {
                return Err(format!("missing pull request #{n}"));
            }
            if row["comments"]["pageInfo"]["hasPreviousPage"] == true {
                let pages = json(&[
                    "api",
                    "--paginate",
                    "--slurp",
                    &format!("repos/{repo}/issues/{n}/comments?per_page=100"),
                ])?;
                row["comments"]["nodes"] = Value::Array(
                    pages
                        .as_array()
                        .ok_or("missing comments")?
                        .iter()
                        .flat_map(|p| p.as_array().into_iter().flatten().cloned())
                        .collect(),
                );
            }
            let commit = row
                .pointer_mut("/commits/nodes/0/commit")
                .ok_or("missing head commit")?;
            let oid = commit["oid"].clone();
            let checks = &mut commit["statusCheckRollup"]["contexts"];
            while checks["pageInfo"]["hasNextPage"] == true {
                let cursor = &checks["pageInfo"]["endCursor"];
                if !cursor.is_string() {
                    return Err("missing check continuation".into());
                }
                let fields = format!(
                    "object(oid:{oid}) {{ ... on Commit {{ statusCheckRollup {{ {} }} }} }}",
                    contexts(*n, cursor)
                );
                let mut page = graphql(repo, &fields)?;
                let next = &mut page["object"]["statusCheckRollup"]["contexts"];
                checks["nodes"]
                    .as_array_mut()
                    .ok_or("missing checks")?
                    .append(next["nodes"].as_array_mut().ok_or("missing check page")?);
                checks["pageInfo"] = next["pageInfo"].take();
            }
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| {
        a["createdAt"]
            .as_str()
            .cmp(&b["createdAt"].as_str())
            .then(a["number"].as_u64().cmp(&b["number"].as_u64()))
    });
    Ok(rows)
}

fn sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn admit(row: &Value, branch: &str, rules: &BTreeSet<String>) -> Result<(Pull, Admission), String> {
    let head = row["headRefOid"]
        .as_str()
        .filter(|s| sha(s))
        .ok_or("invalid head")?;
    let pull = Pull {
        number: row["number"].as_u64().ok_or("missing number")?,
        head: head.into(),
        title: row["title"].as_str().ok_or("missing title")?.into(),
    };
    let sent = format!("<!-- land-queue sent back {head} -->");
    let reason = if row["state"] != "OPEN" {
        Some("not open")
    } else if row["isDraft"] != false {
        Some("draft")
    } else if row["isCrossRepository"] != false {
        Some("from a fork")
    } else if row["baseRefName"] != branch {
        Some("targets another branch")
    } else if row["mergeable"] == "CONFLICTING" {
        Some("resolve the merge conflict")
    } else if row["comments"]["nodes"]
        .as_array()
        .ok_or("missing comments")?
        .iter()
        .any(|c| c["body"].as_str().is_some_and(|b| b.contains(&sent)))
    {
        Some("the queue sent this head back; push a new head")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Ok((pull, Admission::Blocked(reason.into())));
    }
    let commit = &row["commits"]["nodes"][0]["commit"];
    if commit["oid"] != head {
        return Ok((pull, Admission::Waiting));
    }
    Ok((
        pull,
        checks(&commit["statusCheckRollup"]["contexts"]["nodes"], rules),
    ))
}

fn checks(nodes: &Value, rules: &BTreeSet<String>) -> Admission {
    let mut latest = BTreeMap::new();
    for run in nodes
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["isRequired"] == true)
    {
        let (name, time) = if run["context"].is_string() {
            (&run["context"], &run["createdAt"])
        } else {
            (&run["name"], &run["startedAt"])
        };
        let Some(name) = name.as_str() else {
            return Admission::Waiting;
        };
        let time = time.as_str().unwrap_or("");
        let entry = latest.entry(name).or_insert((time, run));
        if time >= entry.0 {
            *entry = (time, run);
        }
    }
    let stage = rules.contains("quick") && rules.contains("check");
    let mut waiting = latest.is_empty()
        || rules
            .iter()
            .any(|name| !(latest.contains_key(name.as_str()) || stage && name == "check"));
    let mut tested = None;
    for (name, (_, run)) in latest {
        let (state, url) = if run["context"].is_string() {
            (&run["state"], &run["targetUrl"])
        } else {
            (&run["conclusion"], &run["detailsUrl"])
        };
        match state.as_str() {
            Some("SUCCESS") if run["context"].is_string() || run["status"] == "COMPLETED" => {
                if name == "check" {
                    tested = run["annotations"]["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|a| a["title"] == "tested base")
                        .find_map(|a| a["message"].as_str().filter(|s| sha(s)))
                        .map(String::from);
                }
            }
            Some("PENDING" | "EXPECTED" | "CANCELLED") | None => waiting = true,
            Some(state) => {
                return Admission::Blocked(format!(
                    "{name} {state} {}",
                    url.as_str().unwrap_or("")
                ));
            }
        }
    }
    if waiting {
        Admission::Waiting
    } else if stage {
        Admission::Stage
    } else {
        Admission::Direct(tested)
    }
}

pub(super) fn ready(repo: &str, branch: &str, numbers: &[u64]) -> Result<Vec<Pull>, String> {
    let all;
    let numbers = if numbers.is_empty() {
        all = open(repo)?;
        &all[..]
    } else {
        numbers
    };
    if numbers.is_empty() {
        return Ok(Vec::new());
    }
    let rules = protection(repo, branch)?;
    let mut ready = Vec::new();
    for row in read(repo, numbers)? {
        let (pull, admission) = admit(&row, branch, &rules)?;
        match admission {
            Admission::Stage | Admission::Direct(_) => ready.push(pull),
            Admission::Blocked(reason) => eprintln!("#{} {}: {reason}", pull.number, pull.title),
            Admission::Waiting => eprintln!("#{} {}: waiting for checks", pull.number, pull.title),
        }
    }
    Ok(ready)
}

fn units<'a>(paths: &'a str, packages: &[&'a str]) -> BTreeSet<&'a str> {
    paths
        .split_terminator('\0')
        .filter(|p| !p.ends_with(".md"))
        .map(|path| {
            let top = path.split('/').next().unwrap_or(path);
            if matches!(
                top,
                ".cargo"
                    | ".config"
                    | ".github"
                    | "Cargo.toml"
                    | "Cargo.lock"
                    | "rust-toolchain.toml"
                    | "flake.nix"
                    | "flake.lock"
            ) {
                return "*";
            }
            packages
                .iter()
                .copied()
                .filter(|dir| {
                    path.strip_prefix(dir)
                        .is_some_and(|rest| rest.starts_with('/'))
                })
                .max_by_key(|dir| dir.len())
                .unwrap_or(top)
        })
        .collect()
}

fn stale(tip: &str, head: &str, tested: Option<&str>) -> Result<bool, String> {
    if tested == Some(tip) {
        return Ok(false);
    }
    let trees = [tip, head].map(|rev| git(&["ls-tree", "-rz", "--name-only", rev]));
    let [base, pr] = trees;
    let (base, pr) = (base?, pr?);
    let dirs: Vec<_> = base
        .split('\0')
        .chain(pr.split('\0'))
        .filter_map(|p| p.strip_suffix("/Cargo.toml"))
        .collect();
    let diff = |range: &str| git(&["diff", "--no-renames", "--name-only", "-z", range, "--"]);
    let paths = diff(&format!("{}...{head}", tested.unwrap_or(tip)))?;
    let changed = units(&paths, &dirs);
    if changed.is_empty() {
        return Ok(false);
    }
    let Some(tested) = tested else {
        return Ok(true);
    };
    let moved_paths = diff(&format!("{tested}..{tip}"))?;
    let moved = units(&moved_paths, &dirs);
    eprintln!("changed by PR: {changed:?}, changed on base: {moved:?}");
    Ok(!moved.is_empty()
        && (changed.contains("*") || moved.contains("*") || !changed.is_disjoint(&moved)))
}

pub(super) fn single(
    repo: &str,
    branch: &str,
    number: u64,
    now: bool,
    dry: bool,
) -> Result<(), String> {
    if !dry && !now && !git(&["ls-remote", "origin", "refs/heads/land-queue-*"])?.is_empty() {
        return Err("the queue is testing a batch; use --now to land independently".into());
    }
    let rules = protection(repo, branch)?;
    let mut previous = String::new();
    let start = Instant::now();
    let id = number.to_string();
    loop {
        let (pull, mut state) = admit(&read(repo, &[number])?[0], branch, &rules)?;
        let head = &pull.head;
        if head == &previous && !matches!(state, Admission::Blocked(_)) {
            state = Admission::Waiting;
        }
        let tested = match state {
            Admission::Blocked(why) => return Err(format!("#{number} {head}: {why}")),
            Admission::Waiting if dry => {
                return Err(format!("#{number} waiting for required checks"));
            }
            Admission::Waiting => {
                if start.elapsed() >= Duration::from_secs(7200) {
                    return Err(format!("#{number} timed out waiting for required checks"));
                }
                eprintln!("#{number} waiting for checks on {head}");
                thread::sleep(Duration::from_secs(60));
                continue;
            }
            Admission::Stage => return super::batch(repo, branch, vec![pull], dry),
            Admission::Direct(tested) => tested,
        };
        let tip = tip(branch)?;
        let tip = tip.as_str();
        eprintln!(
            "#{number} head {head}, {branch} {tip}, tested base {}",
            tested.as_deref().unwrap_or("unknown")
        );
        git(&["fetch", "-q", "--no-tags", "origin", tip, head])?;
        if !stale(tip, head, tested.as_deref())? {
            if dry {
                eprintln!("would squash-merge #{number}");
            } else {
                cmd(
                    "gh",
                    &[
                        "pr",
                        "merge",
                        &id,
                        "-R",
                        repo,
                        "--squash",
                        "--match-head-commit",
                        head,
                    ],
                )?;
            }
            return Ok(());
        }
        if git(&["merge-base", tip, head])? == tip {
            return Err(format!(
                "#{number} already contains {branch} but lacks a current tested base; run the full check or push a new head"
            ));
        }
        if dry {
            return Err(format!("would update #{number} with {branch}"));
        }
        cmd("gh", &["pr", "update-branch", &id, "-R", repo])?;
        previous = pull.head;
    }
}
