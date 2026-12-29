//! What earlier runs establish about work not done yet: which tests exist
//! and what they took, what a comparable build took, whether an identical
//! scope already passed, and which tests nobody has run. Every answer names
//! its runs, and says why when there are none. Nothing here skips a test.
use super::{Level, RunRow, Store, outcomes};
use crate::{
    Tree,
    run::{BaseFailure, BaseFailures},
    select::Plan,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

/// How many recent runs an estimate reads. Each holds its whole test list,
/// so the bound keeps the answer interactive.
const RECENT: usize = 300;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A test's (binary, name) IDs.
type TestId = (i64, i64);

fn executed(status: &str) -> bool {
    matches!(status, "passed" | "failed" | "flaky")
}

fn package(binary: &str) -> &str {
    let binary = crate::junit::binary_id(binary);
    binary.split("::").next().unwrap_or(binary)
}

/// Maps the ID of each pass of a repeated run to its binary's own, so one
/// test counts once.
fn one_per_binary(conn: &rusqlite::Connection) -> rusqlite::Result<HashMap<i64, i64>> {
    let ids: HashMap<String, i64> = conn
        .prepare("SELECT binary, id FROM test_binaries")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids
        .iter()
        .filter_map(|(binary, id)| {
            let own = ids.get(crate::junit::binary_id(binary))?;
            (own != id).then_some((*id, *own))
        })
        .collect())
}

/// The middle and the range of durations, with the runs they come from.
fn spread(samples: &[(i64, i64)]) -> Value {
    let mut durations: Vec<i64> = samples.iter().map(|(_, ms)| *ms).collect();
    let median = super::queries::median(&mut durations);
    json!({"samples": durations.len(), "median_ms": median, "min_ms": durations.first(),
        "max_ms": durations.last(), "runs": samples.iter().map(|(run, _)| run).collect::<Vec<_>>()})
}

impl Store {
    /// A run's outcomes with the passes of a repeated run under one binary.
    fn outcomes_by(
        &self,
        run: i64,
        repeated: &HashMap<i64, i64>,
    ) -> rusqlite::Result<Vec<super::Outcome>> {
        let mut outcomes = self.outcomes(run)?;
        for test in &mut outcomes {
            test.binary = repeated.get(&test.binary).copied().unwrap_or(test.binary);
        }
        Ok(outcomes)
    }

    /// Every checkout this project recorded runs from.
    pub(crate) fn checkouts(&self, project: &str) -> rusqlite::Result<Vec<String>> {
        self.conn
            .prepare("SELECT DISTINCT checkout FROM runs WHERE project = ?1 ORDER BY checkout")?
            .query_map([project], |row| row.get(0))?
            .collect()
    }

    /// The known tests `plan` selects and what comparable earlier runs took.
    ///
    /// The test list of a binary is the newest recorded one, so tests added
    /// since are not counted. A run is comparable when it passed on the same
    /// host and toolchain and built tests of exactly the planned packages.
    pub(crate) fn estimate(
        &self,
        project: &str,
        plan: &Plan,
        members: &BTreeSet<String>,
    ) -> rusqlite::Result<Value> {
        let planned = plan.build.as_ref().unwrap_or(members);
        let (toolchain, host) = (super::toolchain(), super::host());
        let recent = self
            .conn
            .prepare(
                "SELECT id, status, toolchain IS ?2 AND host IS ?3 FROM runs r WHERE project = ?1
                 AND EXISTS (SELECT 1 FROM stages s WHERE s.run = r.id AND s.name = 'test build')
                 ORDER BY id DESC LIMIT ?4",
            )?
            .query_map(params![project, toolchain, host, RECENT as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<(i64, String, bool)>>>()?;
        let names = outcomes::Names::load(&self.conn)?;
        let mut listed: BTreeSet<i64> = BTreeSet::new();
        let mut selected: BTreeSet<TestId> = BTreeSet::new();
        let mut durations: HashMap<TestId, i64> = HashMap::new();
        let mut comparable: BTreeMap<&str, Vec<(i64, i64)>> = BTreeMap::new();
        let repeated = one_per_binary(&self.conn)?;
        for (id, status, same_machine) in &recent {
            let outcomes = self.outcomes_by(*id, &repeated)?;
            let binaries: BTreeSet<i64> = outcomes.iter().map(|test| test.binary).collect();
            let new: BTreeSet<i64> = binaries.difference(&listed).copied().collect();
            for test in &outcomes {
                let key = (test.binary, test.name);
                if new.contains(&test.binary)
                    && test.status != "ignored"
                    && plan.selects(names.binary(test.binary), names.name(test.name))
                {
                    selected.insert(key);
                }
                if executed(test.status) {
                    durations.entry(key).or_insert(test.duration_ms);
                }
            }
            listed.extend(new);
            let built: BTreeSet<&str> = binaries
                .iter()
                .map(|binary| package(names.binary(*binary)))
                .collect();
            if status == "passed"
                && *same_machine
                && !built.is_empty()
                // A package without tests lists no binary.
                && built.iter().all(|package| planned.contains(*package))
                && planned.iter().all(|package| {
                    built.contains(package.as_str())
                        || !listed.iter().any(|b| self::package(names.binary(*b)) == package)
                })
            {
                for stage in ["test build", "test"] {
                    let duration: Option<i64> = self.conn.query_row(
                        "SELECT sum(duration_ms) FROM stages WHERE run = ?1 AND name = ?2 AND ok",
                        params![id, stage],
                        |row| row.get(0),
                    )?;
                    if let Some(duration) = duration {
                        comparable.entry(stage).or_default().push((*id, duration));
                    }
                }
            }
        }
        let known: BTreeSet<&str> = listed
            .iter()
            .map(|binary| package(names.binary(*binary)))
            .collect();
        let without: Vec<&String> = planned
            .iter()
            .filter(|package| !known.contains(package.as_str()))
            .collect();
        let timed: Vec<i64> = selected
            .iter()
            .filter_map(|test| durations.get(test).copied())
            .collect();
        let mut packages: BTreeMap<&str, usize> = BTreeMap::new();
        for (binary, _) in &selected {
            *packages.entry(package(names.binary(*binary))).or_default() += 1;
        }
        let cost = |stage: &str| {
            comparable.get(stage).map_or_else(
                || json!({"samples": 0, "median_ms": null, "reason": "no passed run on this host and toolchain built tests of exactly these packages"}),
                |samples| spread(samples),
            )
        };
        Ok(json!({
            "runs_read": recent.len(),
            "known_tests": selected.len(),
            "known_tests_by_package": packages,
            "packages_without_history": without,
            // Tests run in parallel: this bounds work, not elapsed time.
            "summed_test_ms": {"tests": timed.len(), "ms": timed.iter().sum::<i64>()},
            "test_build": cost("test build"),
            "test": cost("test"),
        }))
    }

    /// Whether this exact test command already passed on this exact source.
    ///
    /// The scope of a run is its command and arguments, HEAD tree,
    /// uncommitted changes, toolchain, host, build environment and shared
    /// crates. All must be recorded and equal, and no run of the same scope
    /// may have failed. Anything short of that is listed with what differs.
    pub(crate) fn reuse(
        &self,
        project: &str,
        args: &[String],
        tree: &Tree,
        linked: bool,
    ) -> rusqlite::Result<Value> {
        let mut refused = Vec::new();
        if tree.git_tree.is_none() || tree.observation_error.is_some() {
            refused.push("this checkout could not be read");
        }
        if linked {
            refused.push("the shared crates are linked to a local checkout");
        }
        let own = args.iter().take_while(|arg| arg.as_str() != "--");
        if own
            .map(|arg| arg.split('=').next().unwrap_or_default())
            .any(|flag| matches!(flag, "--changed" | "--base" | "--failed"))
        {
            refused.push("the arguments select by a comparison or an earlier run");
        }
        let args_json = serde_json::to_string(args).expect("strings serialize");
        let environment = crate::run::environment_digest(std::env::vars_os());
        let (toolchain, host) = (super::toolchain(), super::host());
        let mut query = self.conn.prepare(
            "SELECT id, status, args, git_tree, dirty, toolchain, host, observation_error,
                    (SELECT json_group_array(json(plan)) FROM selections WHERE run = runs.id)
             FROM runs WHERE project = ?1 AND command = 'test'
               AND ((args = ?2 AND git_tree = ?3 AND dirty IS ?4
                     AND toolchain IS ?5 AND host IS ?6 AND observation_error IS NULL)
                 OR id IN (SELECT id FROM runs WHERE project = ?1 AND command = 'test'
                           AND (args = ?2 OR git_tree = ?3) ORDER BY id DESC LIMIT 50))
             ORDER BY id DESC",
        )?;
        let candidates = query.query_map(
            params![
                project,
                args_json,
                tree.git_tree,
                tree.dirty,
                toolchain,
                host
            ],
            |row| {
                let id: i64 = row.get(0)?;
                let status: String = row.get(1)?;
                let mut differs = Vec::new();
                if row.get::<_, String>(2)? != args_json {
                    differs.push("arguments");
                }
                if row.get::<_, Option<String>>(3)? != tree.git_tree {
                    differs.push("commit content");
                }
                if row.get::<_, Option<String>>(4)? != tree.dirty {
                    differs.push("uncommitted changes");
                }
                if row.get::<_, Option<String>>(5)? != toolchain {
                    differs.push("toolchain");
                }
                if row.get::<_, Option<String>>(6)? != host {
                    differs.push("host");
                }
                if row.get::<_, Option<String>>(7)?.is_some() {
                    differs.push("source could not be observed");
                }
                let plans = super::queries::decode_json(&row.get::<_, String>(8)?)?;
                match plans.as_array().map(Vec::as_slice) {
                    None | Some([]) => differs.push("scope not recorded"),
                    Some(plans) => {
                        for plan in plans {
                            if plan["environment"] != environment.as_str() {
                                differs.push("build environment");
                            }
                            if plan["linked_common"] != false {
                                differs.push("linked shared crates");
                            }
                            if !plan["changes"].is_null()
                                || plan["rerun_reports"] != false
                                || !plan["failed_run"].is_null()
                            {
                                differs.push("ran a narrowed selection");
                            }
                        }
                    }
                }
                differs.dedup();
                Ok((id, status, differs))
            },
        )?;
        let mut passed = Vec::new();
        let mut failed = Vec::new();
        let mut near = Vec::new();
        for row in candidates {
            let (id, status, differs) = row?;
            if !differs.is_empty() {
                if near.len() < 10 {
                    near.push(json!({"run": id, "status": status, "differs": differs}));
                }
            } else {
                match status.as_str() {
                    "passed" => passed.push(id),
                    "failed" | "stalled" => failed.push(id),
                    _ => {}
                }
            }
        }
        if !failed.is_empty() {
            refused.push("a run of this exact scope failed");
        }
        if passed.is_empty() {
            refused.push("no run of this exact scope passed");
        }
        Ok(json!({
            "reusable": refused.is_empty(),
            "refused": refused,
            "passed_runs": passed,
            "failed_runs": failed,
            "near_misses": near,
            "not_covered": "time, network, services and files Git ignores can still change a result; this never skips a test",
        }))
    }

    /// Tests recorded in the last `days` days that did not run in them, and
    /// failures that a narrowed passing run of the same source did not
    /// select.
    pub(crate) fn unrun(
        &self,
        project: &str,
        checkouts: &[String],
        days: u32,
    ) -> rusqlite::Result<Value> {
        let now = super::millis(std::time::SystemTime::now());
        let since = now - i64::from(days) * DAY_MS;
        let runs: Vec<_> = self
            .scope_runs(project, checkouts)?
            .into_iter()
            .filter(|run| run.started_ms >= since)
            .collect();
        // Newest listing of each binary; a test missing from it was removed.
        let mut listing: HashMap<i64, i64> = HashMap::new();
        let mut last: HashMap<TestId, i64> = HashMap::new();
        let mut listed: HashMap<TestId, (i64, &'static str)> = HashMap::new();
        let repeated = one_per_binary(&self.conn)?;
        for run in &runs {
            for test in self.outcomes_by(run.id, &repeated)? {
                let key = (test.binary, test.name);
                listing.insert(test.binary, run.id);
                listed.insert(key, (run.id, test.status));
                if executed(test.status) {
                    last.insert(key, run.id);
                }
            }
        }
        let names = outcomes::Names::load(&self.conn)?;
        let current: Vec<_> = listed
            .iter()
            .filter(|((binary, _), (run, _))| listing[binary] == *run)
            .collect();
        let mut unrun: Vec<(&str, &str, &str)> = current
            .iter()
            .filter(|(test, _)| !last.contains_key(test))
            .map(|((binary, name), (_, status))| {
                (names.binary(*binary), names.name(*name), *status)
            })
            .collect();
        unrun.sort_unstable();
        let (ignored, skipped): (Vec<_>, Vec<_>) = unrun
            .into_iter()
            .partition(|(_, _, status)| *status == "ignored");
        let narrowed: Vec<_> = {
            let ids: BTreeSet<i64> = self
                .conn
                .prepare(
                    "SELECT DISTINCT run FROM selections WHERE json_type(plan, '$.changes') = 'object'",
                )?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            runs.iter()
                .filter(|run| run.status == "passed" && ids.contains(&run.id))
                .collect()
        };
        let mut missed = Vec::new();
        for run in &narrowed {
            let Some(tree) = run
                .git_tree
                .as_ref()
                .filter(|_| run.observation_error.is_none())
            else {
                continue;
            };
            let ran: BTreeSet<TestId> = self
                .outcomes_by(run.id, &repeated)?
                .into_iter()
                .filter(|test| executed(test.status))
                .map(|test| (test.binary, test.name))
                .collect();
            for other in runs.iter().filter(|other| {
                other.git_tree.as_ref() == Some(tree)
                    && other.dirty == run.dirty
                    && other.observation_error.is_none()
            }) {
                for test in self.outcomes_by(other.id, &repeated)? {
                    if test.status == "failed" && !ran.contains(&(test.binary, test.name)) {
                        missed.push(json!({"binary": names.binary(test.binary),
                            "name": names.name(test.name), "narrowed_run": run.id,
                            "failed_run": other.id}));
                    }
                }
            }
        }
        let rows = |tests: &[(&str, &str, &str)]| {
            tests
                .iter()
                .map(|(binary, name, _)| json!({"binary": binary, "name": name}))
                .collect::<Vec<_>>()
        };
        Ok(json!({
            "days": days, "runs_read": runs.len(), "tests": current.len(),
            "not_run": rows(&skipped), "ignored": rows(&ignored),
            "narrowed_runs": narrowed.len(), "missed_by_selection": missed,
        }))
    }

    /// Compiler messages that appeared, went away and stayed between two
    /// runs. A message is the same when its package, code, file and first
    /// line are, so moving it within its file changes nothing.
    pub(crate) fn diagnostic_changes(
        &self,
        project: &str,
        before: i64,
        after: i64,
        level: Level,
    ) -> Result<Value, String> {
        type Key = (String, String, Option<String>, Option<String>, String);
        let read = |id: i64| -> Result<(RunRow, BTreeMap<Key, usize>), String> {
            let run = self
                .run(id)
                .map_err(|error| error.to_string())?
                .filter(|run| run.project == project)
                .ok_or_else(|| format!("this project has no run {id}"))?;
            let mut found = BTreeMap::new();
            for d in self
                .diagnostics(id, level)
                .map_err(|error| error.to_string())?
            {
                let message = d.text.lines().next().unwrap_or_default().to_owned();
                *found
                    .entry((d.level, d.package, d.code, d.file, message))
                    .or_default() += 1;
            }
            Ok((run, found))
        };
        let (old, was) = read(before)?;
        let (new, is) = read(after)?;
        for (field, same) in [
            ("command", old.command == new.command),
            ("arguments", old.args == new.args),
        ] {
            if !same {
                return Err(format!(
                    "runs {before} and {after} differ in {field}, so their messages are not comparable"
                ));
            }
        }
        let list = |from: &BTreeMap<Key, usize>, other: &BTreeMap<Key, usize>| {
            from.iter()
                .filter_map(|(key, count)| {
                    let extra = count.saturating_sub(other.get(key).copied().unwrap_or(0));
                    let (level, package, code, file, message) = key;
                    (extra > 0).then(|| {
                        json!({"level": level, "package": package, "code": code, "file": file,
                            "message": message, "count": extra})
                    })
                })
                .collect::<Vec<_>>()
        };
        let unchanged: usize = is
            .iter()
            .map(|(key, count)| (*count).min(was.get(key).copied().unwrap_or(0)))
            .sum();
        // A build that stopped early never reached some packages.
        let complete = self.build_completed(&new).map_err(|e| e.to_string())?;
        let mut answer = json!({"before": before, "after": after, "level": level.as_str(),
            "new": list(&is, &was), "unchanged": unchanged,
            "gone": null, "not_seen": null});
        answer[if complete { "gone" } else { "not_seen" }] = json!(list(&was, &is));
        Ok(answer)
    }

    /// Whether a run's build stages all succeeded, so that a message it does
    /// not have is gone and not merely unreached.
    fn build_completed(&self, run: &RunRow) -> rusqlite::Result<bool> {
        if run.status == "passed" {
            return Ok(true);
        }
        let failed: Option<String> = self
            .conn
            .query_row(
                "SELECT name FROM stages WHERE run = ?1 AND NOT ok ORDER BY position LIMIT 1",
                [run.id],
                |row| row.get(0),
            )
            .optional()?;
        // Tests run only after everything selected was built.
        Ok(run.command == "test" && failed.as_deref() == Some("test"))
    }

    /// The run of the same command and arguments before `run`, preferring
    /// its own checkout.
    pub(crate) fn previous(&self, run: &RunRow) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM runs WHERE project = ?1 AND command = ?2 AND args = ?3 AND id < ?4
                 AND status IN ('passed', 'failed') ORDER BY checkout = ?5 DESC, id DESC LIMIT 1",
                params![run.project, run.command, run.args, run.id, run.checkout],
                |row| row.get(0),
            )
            .optional()
    }

    /// The failing runs of one test in other checkouts over the last week.
    pub(crate) fn failed_elsewhere(
        &self,
        run: &RunRow,
        binary: &str,
        name: &str,
    ) -> rusqlite::Result<Vec<i64>> {
        self.conn
            .prepare_cached(
                "SELECT DISTINCT r.id FROM test_results t JOIN runs r ON r.id = t.run
                 WHERE t.name = (SELECT id FROM test_names WHERE name = ?1)
                   AND t.binary = (SELECT id FROM test_binaries WHERE binary = ?2)
                   AND t.status = 'failed' AND r.project = ?3 AND r.checkout != ?4
                   AND r.head IS NOT ?5 AND r.started_ms BETWEEN ?6 AND ?7
                 ORDER BY r.id DESC LIMIT 5",
            )?
            .query_map(
                params![
                    name,
                    binary,
                    run.project,
                    run.checkout,
                    run.head,
                    run.started_ms - 7 * DAY_MS,
                    run.started_ms + 7 * DAY_MS
                ],
                |row| row.get(0),
            )?
            .collect()
    }

    /// Which of a run's failed tests had already failed without its change:
    /// on the default branch at or shortly before the commit the change
    /// starts from. The nearest commit whose tree a clean run tested decides
    /// each test, so one fixed since is not named. A merge check's run
    /// counts, because the merge commit has the tree it tested.
    pub(crate) fn failed_on_base(&self, run: i64, root: &Path) -> rusqlite::Result<BaseFailures> {
        let mut found = BaseFailures::new();
        let Some(row) = self.run(run)? else {
            return Ok(found);
        };
        let mut open: HashMap<(i64, i64), (String, String)> = HashMap::new();
        for test in self.failures(run)? {
            if test.status == "failed"
                && let Some(ids) = outcomes::test_id(&self.conn, &test.binary, &test.name)?
            {
                open.insert(ids, (test.binary, test.name));
            }
        }
        // Without the commit or a default branch here there is no base to
        // compare with, as in a repository of its own.
        let commits = row
            .head
            .as_deref()
            .and_then(|head| crate::select::base_commits(root, head).ok())
            .unwrap_or_default();
        let trees: Vec<&str> = commits.iter().map(|(tree, _)| tree.as_str()).collect();
        // json_each's key is the commit's distance from the base.
        let candidates: Vec<(i64, usize)> = self
            .conn
            .prepare(
                "SELECT r.id, min(t.key) FROM runs r JOIN json_each(?1) t ON t.value = r.git_tree
                 WHERE r.project = ?2 AND r.id < ?3 AND r.dirty IS NULL
                   AND r.observation_error IS NULL AND r.status IN ('passed', 'failed')
                 GROUP BY r.id ORDER BY min(t.key), r.id DESC",
            )?
            .query_map(
                params![
                    serde_json::to_string(&trees).expect("strings serialize"),
                    row.project,
                    run
                ],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as usize)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        for (earlier, behind) in candidates {
            if open.is_empty() {
                break;
            }
            for test in self.outcomes(earlier)? {
                if !executed(test.status) {
                    continue;
                }
                if let Some(name) = open.remove(&(test.binary, test.name))
                    && test.status == "failed"
                {
                    let commit = commits[behind].1.clone();
                    let failure = BaseFailure {
                        run: earlier,
                        commit,
                        behind,
                    };
                    found.insert(name, failure);
                }
            }
        }
        Ok(found)
    }

    /// Up to three recorded test names containing `text`.
    pub(crate) fn names_like(&self, text: &str) -> rusqlite::Result<Vec<String>> {
        self.conn
            .prepare_cached(
                "SELECT name FROM test_names WHERE instr(name, ?1) ORDER BY id DESC LIMIT 3",
            )?
            .query_map([text], |row| row.get(0))?
            .collect()
    }

    /// A run's tests counted by binary and status.
    pub(crate) fn binary_counts(
        &self,
        run: i64,
    ) -> rusqlite::Result<Vec<(String, &'static str, i64)>> {
        let mut counts = BTreeMap::<(i64, &'static str), i64>::new();
        for test in self.outcomes(run)? {
            *counts.entry((test.binary, test.status)).or_default() += 1;
        }
        let names = outcomes::Names::load(&self.conn)?;
        Ok(counts
            .into_iter()
            .map(|((binary, status), count)| (names.binary(binary).to_owned(), status, count))
            .collect())
    }

    /// What each nextest step of a run was asked to run.
    pub(crate) fn selections(&self, run: i64) -> rusqlite::Result<Vec<Value>> {
        self.conn
            .prepare("SELECT plan FROM selections WHERE run = ?1 ORDER BY position")?
            .query_map([run], |row| {
                super::queries::decode_json(&row.get::<_, String>(0)?)
            })?
            .collect()
    }

    /// What Cargo reported for each build of a run.
    pub(crate) fn builds(&self, run: i64) -> rusqlite::Result<Vec<Value>> {
        self.conn
            .prepare(
                "SELECT stage, fresh, rebuilt, after_ms FROM builds
                 LEFT JOIN first_errors USING (run, position) WHERE run = ?1 ORDER BY position",
            )?
            .query_map([run], |row| {
                Ok(
                    json!({"stage": row.get::<_, String>(0)?, "fresh": row.get::<_, i64>(1)?,
                    "compiled": super::queries::decode_json(&row.get::<_, String>(2)?)?,
                    "first_error_ms": row.get::<_, Option<i64>>(3)?}),
                )
            })?
            .collect()
    }

    /// A run's stages in order: name, duration and whether it succeeded.
    pub(crate) fn stages(&self, run: i64) -> rusqlite::Result<Vec<(String, i64, bool)>> {
        self.conn
            .prepare("SELECT name, duration_ms, ok FROM stages WHERE run = ?1 ORDER BY position")?
            .query_map([run], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect()
    }

    /// The newest run a job runner's job recorded.
    pub(crate) fn job_run(&self, project: &str, job: &str) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM runs WHERE project = ?1 AND job_id = ?2 ORDER BY id DESC LIMIT 1",
                [project, job],
                |row| row.get(0),
            )
            .optional()
    }

    /// The job runner's identity for the job that made a run.
    pub(crate) fn job_of(&self, run: i64) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT job_id FROM runs WHERE id = ?1", [run], |row| {
                row.get(0)
            })
    }

    /// Whether `run` checked exactly the source in `tree`.
    pub(crate) fn checked(&self, run: i64, tree: &Tree) -> rusqlite::Result<bool> {
        if tree.git_tree.is_none() || tree.observation_error.is_some() {
            return Ok(false);
        }
        self.conn.query_row(
            "SELECT git_tree IS ?2 AND dirty IS ?3 AND observation_error IS NULL
             FROM runs WHERE id = ?1",
            params![run, tree.git_tree, tree.dirty],
            |row| row.get(0),
        )
    }

    /// The newest run of the same committed tree in another checkout, such
    /// as the snapshot a job runner checked.
    pub(crate) fn same_tree_run(&self, project: &str, tree: &str) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM runs WHERE project = ?1 AND git_tree = ?2 ORDER BY id DESC LIMIT 1",
                [project, tree],
                |row| row.get(0),
            )
            .optional()
    }
}

#[cfg(test)]
mod tests;
