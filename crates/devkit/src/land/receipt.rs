//! Every merge request is recorded before it is sent. An attempt stays open
//! until it is known what became of it: its pull request landed, was closed,
//! or stayed open for [`FOLLOWED`]. Each cycle looks at the open ones first, so
//! a merge that GitHub completes late, or whose reply was lost, is recorded.
use super::{Pull, api, gate, git, pulls, tip};
use crate::history::Store;
use rusqlite::params;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long an attempt whose pull request stays open is followed.
const FOLLOWED: Duration = Duration::from_secs(7 * 24 * 60 * 60);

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

    fn settle(&self, outcome: &str, sha: Option<&str>, data: Value) -> Result<(), String> {
        let changed = self
            .store
            .connection()
            .execute(
                "UPDATE landings SET outcome=?,sha=?,observation=?,recorded_ms=?
                 WHERE id=? AND outcome IS NULL",
                params![outcome, sha, data.to_string(), now(), self.id],
            )
            .map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("landing already settled".into());
        }
        Ok(())
    }

    /// This pull request did not land through this attempt, for `reason`.
    fn not_landed(&self, reason: &str) -> Result<(), String> {
        self.settle("not landed", None, json!({"reason": reason}))
    }

    fn scope(&self, field: &str) -> Result<&str, String> {
        self.intent["scope"][field]
            .as_str()
            .ok_or_else(|| format!("missing {field}"))
    }

    fn number(&self) -> Result<u64, String> {
        self.intent["scope"]["number"]
            .as_u64()
            .ok_or_else(|| "missing number".into())
    }

    /// The pull request now. With `wait`, read again for a few seconds: an
    /// accepted merge can precede its visibility at the read endpoint.
    fn pull(&self, wait: bool) -> Result<Value, String> {
        let path = format!("repos/{}/pulls/{}", self.scope("repo")?, self.number()?);
        let mut pr = api(&path)?;
        for delay in [1, 2, 4] {
            if !wait || pr["merged"] == true {
                break;
            }
            std::thread::sleep(Duration::from_secs(delay));
            pr = api(&path)?;
        }
        Ok(pr)
    }

    /// What became of the request GitHub answered with `reply`: the commit it
    /// landed as, or why it did not land yet. An error means that something
    /// landed which was not checked. `mergeable` is what GitHub had computed
    /// before the request.
    pub fn observe(
        &self,
        reply: Result<String, String>,
        mergeable: bool,
        branch: &str,
    ) -> Result<Result<String, String>, String> {
        let pr = self.pull(true)?;
        if pr["merged"] != true {
            let reason = reply
                .err()
                .unwrap_or_else(|| "accepted, but the pull request is still open".into());
            let of_change = mergeable && refuses_change(&reason);
            self.keep_open(&pr, &reason, of_change)?;
            return Ok(Err(reason));
        }
        match self.record(&pr, Some(&reply), branch)? {
            Landing::Checked(sha) => Ok(Ok(sha)),
            Landing::Elsewhere(reason) => Ok(Err(reason)),
            Landing::Unchecked => Err(self.unchecked()?),
        }
    }

    fn unchecked(&self) -> Result<String, String> {
        Ok(format!(
            "{} after #{} differs from the tested chain",
            self.scope("branch")?,
            self.number()?
        ))
    }

    /// Withdraw the status this attempt posted and go on following it.
    fn keep_open(&self, pr: &Value, reason: &str, of_change: bool) -> Result<(), String> {
        gate::withdraw(
            self.scope("repo")?,
            self.scope("head")?,
            &self.intent,
            "Not merged",
        )?;
        let observation = json!({"error": reason, "refused": refused(reason),
            "of_change": of_change,
            "state": pr["state"], "head": pr["head"]["sha"]});
        self.store
            .connection()
            .execute(
                "UPDATE landings SET observation=?,recorded_ms=? WHERE id=?",
                params![observation.to_string(), now(), self.id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Look again at an attempt of an earlier cycle or controller.
    fn follow(&self, observed: bool, started_ms: i64, branch: &str) -> Result<(), String> {
        let looked = self.look(observed, branch);
        if now() - started_ms < FOLLOWED.as_millis() as i64 || looked == Ok(true) {
            return looked.map(|_| ());
        }
        // The last look can fail like those before it, for a repository or
        // pull request that is gone. The attempt ends all the same.
        let reason = "the pull request was not seen to land in seven days";
        self.not_landed(&match looked {
            Err(error) => format!("{reason}: {error}"),
            Ok(_) => reason.to_owned(),
        })
    }

    /// Whether this look settled the attempt.
    fn look(&self, observed: bool, branch: &str) -> Result<bool, String> {
        let pr = self.pull(!observed)?;
        if pr["merged"] == true {
            return match self.record(&pr, None, branch)? {
                // Settled as a mismatch, which is reported.
                Landing::Unchecked => {
                    eprintln!("land: {}", self.unchecked()?);
                    Ok(true)
                }
                _ => Ok(true),
            };
        }
        if !observed {
            self.keep_open(&pr, "interrupted before confirmation", false)?;
        }
        let closed = pr["state"] == "closed";
        if closed {
            self.not_landed("the pull request was closed")?;
        }
        Ok(closed)
    }

    /// Record the landing of a merged pull request.
    fn record(
        &self,
        pr: &Value,
        reply: Option<&Result<String, String>>,
        branch: &str,
    ) -> Result<Landing, String> {
        let (repo, number) = (self.scope("repo")?, self.number()?);
        let scope = &self.intent["scope"];
        let sha = pr["merge_commit_sha"]
            .as_str()
            .ok_or("missing merged SHA")?;
        if pr["head"]["sha"] != scope["head"] {
            let reason = format!("another head landed as {sha}");
            self.not_landed(&reason)?;
            return Ok(Landing::Elsewhere(reason));
        }
        let landed = api(&format!("repos/{repo}/git/commits/{sha}"))?;
        let message = landed["message"].as_str().ok_or("missing merge message")?;
        let title = message.lines().next().unwrap_or_default();
        let parents = landed["parents"].as_array().ok_or("missing parents")?;
        let checked = reply
            .and_then(|reply| reply.as_ref().ok())
            .is_none_or(|reply| reply == sha)
            && landed["sha"] == sha
            && landed["tree"]["sha"] == scope["tree"]
            && parents.len() == 1
            && parents[0]["sha"] == scope["parent"]
            && title == self.intent["subject"];
        if self.another_landed(sha, (!checked).then_some(&landed))? {
            let reason = format!("another attempt landed as {sha}");
            self.not_landed(&reason)?;
            return Ok(Landing::Elsewhere(reason));
        }
        let reviews = pulls::pages(&format!("repos/{repo}/pulls/{number}/reviews?per_page=100"))?
            .into_iter()
            .map(|r| {
                json!({
                    "login":r["user"]["login"], "state":r["state"],
                    "commit":r["commit_id"], "submitted_at":r["submitted_at"]
                })
            })
            .collect::<Vec<_>>();
        let coauthors: Vec<_> = message
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(key, _)| key.eq_ignore_ascii_case("Co-authored-by"))
            .map(|(_, value)| value.trim())
            .collect();
        let author = landed["author"]["email"].as_str().unwrap_or_default();
        let missing = missing_coauthors(&self.intent["sources"], &coauthors, author);
        if !missing.is_empty() {
            eprintln!("land: #{number} landed without its co-authors {missing:?}");
        }
        let current = tip(branch)?;
        self.settle(if checked {"merged"} else {"mismatch"}, Some(sha), json!({
            "sha":sha,"reply":reply.and_then(|r| r.as_ref().ok()),
            "error":reply.and_then(|r| r.as_ref().err()),"title":title,"pr_title":pr["title"],
            "submitter":pr["user"]["login"],"merged_by":pr["merged_by"]["login"],
            "merged_at":pr["merged_at"],"author":landed["author"],"committer":landed["committer"],
            "coauthors":coauthors,"missing_coauthors":missing,
            "reviews":reviews,"parents":parents,"tree":landed["tree"]["sha"],
            "verified":landed["verification"]["verified"],"reason":landed["verification"]["reason"],
            "ref":current,"observed_branch":branch,"observed_ms":now()
        }))?;
        Ok(if checked {
            Landing::Checked(sha.to_owned())
        } else {
            Landing::Unchecked
        })
    }

    /// Whether `sha` is recorded for another attempt of this pull request, or
    /// `landed`, which is not what this one asked for, is what another did.
    fn another_landed(&self, sha: &str, landed: Option<&Value>) -> Result<bool, String> {
        self.store
            .connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM landings WHERE repo=? AND number=? AND id<>?
                 AND (sha=? OR (json_extract(intent,'$.scope.parent')=?
                 AND json_extract(intent,'$.scope.tree')=?)))",
                params![
                    self.scope("repo")?,
                    i64::try_from(self.number()?).map_err(|e| e.to_string())?,
                    self.id,
                    sha,
                    landed.and_then(|l| l["parents"][0]["sha"].as_str()),
                    landed.and_then(|l| l["tree"]["sha"].as_str())
                ],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())
    }
}

enum Landing {
    /// As this attempt checked it.
    Checked(String),
    /// This attempt's head on another parent, or as another tree or subject.
    Unchecked,
    /// Not through this attempt.
    Elsewhere(String),
}

/// Whether GitHub answered that it did not merge.
fn refused(reason: &str) -> bool {
    ["HTTP 405", "HTTP 409", "merge refused for #"]
        .iter()
        .any(|answer| reason.contains(answer))
}

/// Whether GitHub refused the change itself, once it had computed that the
/// head merges. A modified base follows our own merges, and a rule of the
/// repository holds for every change.
fn refuses_change(reason: &str) -> bool {
    reason.contains("HTTP 405") && reason.contains("is not mergeable")
}

/// The recorded co-authors, by address, that the landed message lacks.
fn missing_coauthors<'a>(sources: &'a Value, landed: &[&str], author: &str) -> Vec<&'a str> {
    let address = |person: &str| {
        person
            .rsplit_once('<')
            .map_or(person, |(_, address)| address.trim_end_matches('>'))
            .to_ascii_lowercase()
    };
    let present: Vec<_> = landed
        .iter()
        .copied()
        .chain([author])
        .map(address)
        .collect();
    let mut missing: Vec<_> = sources
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| source["coauthors"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|person| !present.contains(&address(person)))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    missing
}

/// How often GitHub refused to merge one head.
pub(super) struct Refusals {
    pub any: i64,
    /// For a reason that lies in the change.
    pub of_change: i64,
}

pub(super) fn refusals(repo: &str, p: &Pull) -> Result<Refusals, String> {
    open()?
        .connection()
        .query_row(
            "SELECT count(*), count(*) FILTER (WHERE json_extract(observation,'$.of_change'))
             FROM landings WHERE repo=? AND number=?
             AND json_extract(intent,'$.scope.head')=? AND json_extract(observation,'$.refused')",
            params![
                repo,
                i64::try_from(p.number).map_err(|e| e.to_string())?,
                p.head
            ],
            |row| {
                Ok(Refusals {
                    any: row.get(0)?,
                    of_change: row.get(1)?,
                })
            },
        )
        .map_err(|e| e.to_string())
}

/// Look at every attempt that is still open, those GitHub refused last: of two
/// that asked for the same commit, the other one landed. What became of an
/// earlier attempt says nothing against the changes waiting now, so it is only
/// reported.
pub(super) fn follow(repo: &str, branch: &str) -> Result<(), String> {
    let store = open()?;
    let rows = store
        .connection()
        .prepare(
            "SELECT id,intent,observation IS NOT NULL,started_ms FROM landings
             WHERE repo=? AND outcome IS NULL
             ORDER BY json_extract(observation,'$.refused'), id DESC",
        )
        .and_then(|mut q| {
            q.query_map([repo], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| e.to_string())?;
    for (id, intent, observed, started_ms) in rows {
        let attempt = Attempt {
            store: open()?,
            id,
            intent: serde_json::from_str(&intent).map_err(|e| e.to_string())?,
        };
        if let Err(error) = attempt.follow(observed, started_ms, branch) {
            eprintln!("land: following an earlier attempt: {error}");
        }
    }
    Ok(())
}
