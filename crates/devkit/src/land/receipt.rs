//! Write the intent before PUT. A controller that lost the reply (or died
//! before recording it) reconciles this same row before listing open PRs.
use super::{Pull, api, gate, git, pulls, tip};
use crate::history::Store;
use rusqlite::params;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn open() -> Result<Store, String> {
    let store = Store::open().map_err(|e| e.to_string())?;
    store
        .connection()
        .execute_batch(
            "
        PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS landings (
            id INTEGER PRIMARY KEY,
            repo TEXT NOT NULL, branch TEXT NOT NULL, number INTEGER NOT NULL,
            intent TEXT NOT NULL, started_ms INTEGER NOT NULL,
            sha TEXT, outcome TEXT, observation TEXT, recorded_ms INTEGER,
            UNIQUE(repo, number, sha)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS pending_landing
            ON landings(repo) WHERE outcome IS NULL;
    ",
        )
        .map_err(|e| e.to_string())?;
    Ok(store)
}

pub(super) fn sources(base: &str, p: &Pull) -> Result<Value, String> {
    let log = git(&[
        "log",
        "--reverse",
        "--topo-order",
        "-z",
        "--format=%H%x00%an%x00%ae%x00%aI%x00%P%x00%cn%x00%ce%x00%(trailers:key=Co-authored-by,valueonly,separator=%x0A)",
        &format!("{base}..{}", p.head),
    ])?;
    let mut commits = vec![];
    let mut fields = log.split_terminator('\0');
    while let Some(sha) = fields.next() {
        let name = fields.next().ok_or("missing source author")?;
        let email = fields.next().ok_or("missing source email")?;
        let authored = fields.next().ok_or("missing source author time")?;
        let parents: Vec<_> = fields
            .next()
            .ok_or("missing source parents")?
            .split_whitespace()
            .collect();
        let committer = fields.next().ok_or("missing source committer")?;
        let committer_email = fields.next().ok_or("missing source committer email")?;
        let coauthors: Vec<_> = fields
            .next()
            .ok_or("missing source trailers")?
            .lines()
            .collect();
        commits.push(json!({
            "sha":sha, "parents":parents, "name":name, "email":email,
            "authored":authored, "coauthors":coauthors,
            "committer":{"name":committer,"email":committer_email}
        }));
    }
    Ok(json!(commits))
}

pub(super) fn lock(repo: &str) -> Result<std::fs::File, String> {
    let _store = open()?;
    let path = Store::path().with_file_name(format!(
        "landing-{}.lock",
        blake3::hash(repo.to_ascii_lowercase().as_bytes())
    ));
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.try_lock()
        .map_err(|e| format!("landing queue lock for {repo}: {e}"))?;
    Ok(file)
}

pub(super) struct Attempt {
    store: Store,
    id: i64,
    intent: Value,
}

impl Attempt {
    pub fn begin(repo: &str, branch: &str, p: &Pull, intent: Value) -> Result<Self, String> {
        let store = open()?;
        let db = store.connection();
        db.execute(
            "INSERT INTO landings(repo,branch,number,intent,started_ms) VALUES(?,?,?,?,?)",
            params![
                repo,
                branch,
                i64::try_from(p.number).map_err(|e| e.to_string())?,
                intent.to_string(),
                now()
            ],
        )
        .map_err(|e| e.to_string())?;
        let id = db.last_insert_rowid();
        Ok(Self { store, id, intent })
    }

    fn finish(&self, outcome: &str, data: Value) -> Result<(), String> {
        let changed = self.store.connection().execute(
            "UPDATE landings SET outcome=?,observation=?,recorded_ms=?,sha=COALESCE(?,sha) WHERE id=? AND (outcome IS NULL OR outcome IN ('unconfirmed','not merged'))",
            params![outcome,data.to_string(),now(),data["sha"].as_str(),self.id]).map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("landing already settled".into());
        }
        Ok(())
    }

    pub fn observe(
        &self,
        reply: Result<String, String>,
        branch: &str,
    ) -> Result<Option<String>, String> {
        self.reconcile(reply, branch, false)
    }

    fn reconcile(
        &self,
        reply: Result<String, String>,
        default_branch: &str,
        follow_up: bool,
    ) -> Result<Option<String>, String> {
        let scope = &self.intent["scope"];
        let repo = scope["repo"].as_str().ok_or("missing repository")?;
        let branch = scope["branch"].as_str().ok_or("missing branch")?;
        let number = scope["number"].as_u64().ok_or("missing number")?;
        if let Ok(sha) = &reply {
            self.store
                .connection()
                .execute(
                    "UPDATE landings SET sha=? WHERE id=? AND sha IS NULL",
                    params![sha, self.id],
                )
                .map_err(|e| e.to_string())?;
        }
        let path = format!("repos/{repo}/pulls/{number}");
        let mut pr = api(&path)?;
        let reason = reply
            .as_ref()
            .err()
            .map(String::as_str)
            .unwrap_or("accepted");
        let refused = reason.contains("HTTP 405")
            || reason.contains("HTTP 409")
            || reason.starts_with("merge refused for #");
        if !refused && !follow_up {
            // A lost response can precede visibility at the read endpoint.
            for delay in [1, 2, 4] {
                if pr["merged"] == true {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(delay));
                pr = api(&path)?;
            }
        }
        let renamed = branch != default_branch;
        if pr["merged"] == false && reply.is_err() {
            if follow_up {
                return Ok(None);
            }
            let head = scope["head"].as_str().ok_or("missing head")?;
            let stable = !renamed
                && pr["state"] == "open"
                && pr["head"]["sha"] == head
                && pr["base"]["ref"] == branch
                && tip(branch)? == scope["parent"];
            gate::withdraw(
                repo,
                head,
                &self.intent,
                if refused {
                    "Merge refused"
                } else if !stable {
                    "Landing inputs changed"
                } else {
                    "Merge not confirmed"
                },
            )?;
            let disposition = if refused {
                "refused"
            } else if stable {
                "not merged"
            } else {
                "unconfirmed"
            };
            self.finish(disposition,json!({"error":reason,"state":pr["state"],"head":pr["head"]["sha"],"stable":stable}))?;
            return Ok(None);
        }
        if pr["merged"] != true {
            return Err(format!("unconfirmed merge of #{number}"));
        }
        let sha = pr["merge_commit_sha"]
            .as_str()
            .ok_or("missing merged SHA")?;
        let landed = api(&format!("repos/{repo}/git/commits/{sha}"))?;
        let reviews = pulls::pages(&format!("repos/{repo}/pulls/{number}/reviews?per_page=100"))?
            .into_iter()
            .map(|r| {
                json!({
                    "login":r["user"]["login"], "state":r["state"],
                    "commit":r["commit_id"], "submitted_at":r["submitted_at"]
                })
            })
            .collect::<Vec<_>>();
        let current = tip(default_branch)?;
        let observed = now();
        let message = landed["message"].as_str().ok_or("missing merge message")?;
        let title = message.lines().next().unwrap_or_default();
        let coauthors: Vec<_> = message
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(key, _)| key.eq_ignore_ascii_case("Co-authored-by"))
            .map(|(_, value)| value.trim())
            .collect();
        let valid = reply.as_ref().ok().is_none_or(|s| s == sha)
            && pr["head"]["sha"] == scope["head"]
            && (pr["base"]["ref"] == branch || (renamed && pr["base"]["ref"] == default_branch))
            && landed["sha"] == sha
            && landed["tree"]["sha"] == scope["tree"]
            && landed["parents"]
                .as_array()
                .is_some_and(|p| p.len() == 1 && p[0]["sha"] == scope["parent"])
            && title == self.intent["subject"];
        self.finish(if valid {"merged"} else {"mismatch"}, json!({
            "sha":sha,"reply":reply.as_ref().ok(),"error":reply.as_ref().err(),"title":title,"pr_title":pr["title"],
            "submitter":pr["user"]["login"],"merged_by":pr["merged_by"]["login"],
            "merged_at":pr["merged_at"],"author":landed["author"],"committer":landed["committer"],
            "coauthors":coauthors,
            "reviews":reviews,"parents":landed["parents"],"tree":landed["tree"]["sha"],
            "verified":landed["verification"]["verified"],"reason":landed["verification"]["reason"],
            "ref":current,"observed_branch":default_branch,"observed_ms":observed
        }))?;
        if !valid {
            return Err(format!(
                "{branch} after #{number} differs from the tested chain"
            ));
        }
        if current != sha {
            return Err(format!("{branch} moved after #{number}"));
        }
        Ok(Some(sha.to_owned()))
    }
}

pub(super) fn recover(repo: &str, branch: &str) -> Result<(), String> {
    let store = open()?;
    // Keep an eye on an uncertain PUT even after the bounded wait. A
    // fresher intent for this same PR takes over reconciliation.
    let rows = store
        .connection()
        .prepare(
            "SELECT id,intent,sha,outcome FROM landings l WHERE repo=? AND
         (outcome IS NULL OR (outcome IN ('not merged','unconfirmed') AND NOT EXISTS
         (SELECT 1 FROM landings n WHERE n.repo=l.repo AND n.number=l.number AND n.id>l.id)))
         ORDER BY id DESC",
        )
        .and_then(|mut q| {
            q.query_map([repo], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| e.to_string())?;
    for (id, intent, sha, outcome) in rows {
        let attempt = Attempt {
            store: open()?,
            id,
            intent: serde_json::from_str(&intent).map_err(|e| e.to_string())?,
        };
        attempt.reconcile(
            sha.ok_or_else(|| "interrupted before confirmation".into()),
            branch,
            outcome.is_some(),
        )?;
    }
    Ok(())
}
