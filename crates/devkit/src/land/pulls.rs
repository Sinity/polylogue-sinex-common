//! Admission is independent of the status this queue produces. A previously
//! posted GitHub status never stands in for a verified host result.
use super::{api, read};
use serde_json::Value;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub(super) struct Pull {
    pub number: u64,
    pub head: String,
    pub title: String,
    /// GitHub has computed that the head merges. It has not while it is still
    /// computing.
    pub mergeable: bool,
}

impl Pull {
    /// Whether `other` is this request with the same head and title.
    pub fn is_still(&self, other: &Self) -> bool {
        self.number == other.number && self.head == other.head && self.title == other.title
    }
}

fn eligible(pr: &Value, repo: &str, branch: &str, verify: bool) -> bool {
    pr["state"] == "open"
        && (verify || pr["draft"] == false)
        && pr["base"]["ref"] == branch
        && pr["head"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
        && pr["mergeable"] != false
}

pub(super) fn pages(path: &str) -> Result<Vec<Value>, String> {
    let pages: Vec<Vec<Value>> =
        serde_json::from_str(&read("gh", &["api", "--paginate", "--slurp", path])?)
            .map_err(|e| e.to_string())?;
    Ok(pages.into_iter().flatten().collect())
}

pub(super) fn ready(
    repo: &str,
    branch: &str,
    numbers: &[u64],
    verify: bool,
) -> Result<Vec<Pull>, String> {
    list(repo, branch, numbers, verify, false)
}

pub(super) fn list(
    repo: &str,
    branch: &str,
    numbers: &[u64],
    verify: bool,
    notify: bool,
) -> Result<Vec<Pull>, String> {
    let rows = if numbers.is_empty() {
        pages(&format!(
            "repos/{repo}/pulls?state=open&sort=created&direction=asc&per_page=100"
        ))?
    } else {
        numbers
            .iter()
            .map(|n| api(&format!("repos/{repo}/pulls/{n}")))
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut ready = vec![];
    for pr in rows {
        if !eligible(&pr, repo, branch, verify) {
            continue;
        }
        let number = pr["number"].as_u64().ok_or("missing pull request number")?;
        let head = pr["head"]["sha"]
            .as_str()
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("invalid head SHA")?;
        let marker = format!("<!-- land-queue sent back {head} -->");
        let comments = pages(&format!(
            "repos/{repo}/issues/{number}/comments?per_page=100"
        ))?;
        if !pr["auto_merge"].is_null() {
            let notice = format!("<!-- land-queue auto-merge {head} -->");
            if notify
                && !comments.iter().any(|c| {
                    c["body"]
                        .as_str()
                        .is_some_and(|body| body.starts_with(&notice))
                })
            {
                super::cmd(
                    "gh",
                    &[
                        "pr",
                        "comment",
                        &number.to_string(),
                        "-R",
                        repo,
                        "--body",
                        &format!(
                            "{notice}\nDisable auto-merge before submitting this change to the landing queue."
                        ),
                    ],
                )?;
            }
            continue;
        }
        if comments.iter().any(|c| {
            c["body"]
                .as_str()
                .is_some_and(|body| body.starts_with(&marker))
        }) {
            eprintln!("#{number} sent back; push a new head");
            continue;
        }
        let title = pr["title"].as_str().ok_or("missing title")?.trim();
        if title.contains(['\n', '\r'])
            || title
                .split_whitespace()
                .filter(|w| w.chars().any(char::is_alphabetic))
                .take(2)
                .count()
                < 2
        {
            eprintln!("left out #{number}: descriptive title required");
            continue;
        }
        ready.push(Pull {
            number,
            head: head.into(),
            title: title.into(),
            mergeable: pr["mergeable"] == true,
        });
        if ready.len() == 8 {
            break;
        }
    }
    Ok(ready)
}
