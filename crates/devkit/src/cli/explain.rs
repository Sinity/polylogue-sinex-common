//! The answers of `changed --explain` and of the history queries that say
//! what earlier runs do and do not cover, as text or JSON.
use super::{quote, with_store};
use crate::{
    Tree,
    select::{Changes, Rule, Workspace},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

fn texts(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn cost(estimate: &Value) -> String {
    let seconds = |field: &str| estimate[field].as_f64().unwrap_or_default() / 1000.0;
    match estimate["samples"].as_u64() {
        Some(samples) if samples > 0 => format!(
            "median {:.1}s, {:.1}s to {:.1}s over {samples} comparable runs",
            seconds("median_ms"),
            seconds("min_ms"),
            seconds("max_ms")
        ),
        _ => format!(
            "unknown: {}",
            estimate["reason"].as_str().unwrap_or("not recorded")
        ),
    }
}

/// What the changes since `base` select, by file, and what running that
/// has taken before. History that cannot be read leaves the plan standing.
pub(super) fn changed(
    project: &str,
    root: &Path,
    base: &str,
    json: bool,
) -> Result<String, String> {
    let workspace = Workspace::read(root)?;
    let source = Tree::observe(root);
    let plan = workspace.plan(&Changes::capture(root, base, &source)?)?;
    let members: BTreeSet<String> = workspace
        .members()
        .map(|(name, _)| name.to_owned())
        .collect();
    let mut estimate = Value::Null;
    let read = if plan.selection.is_empty() {
        Ok(())
    } else {
        with_store(|store| {
            estimate = store
                .estimate(project, &plan, &members)
                .map_err(|e| e.to_string())?;
            Ok(())
        })
    };
    let run = (!plan.selection.is_empty()).then(|| {
        format!(
            "{} test --base {}",
            crate::cargo::xtask(root),
            quote(&plan.merge_base)
        )
    });
    if json {
        let mut answer = plan.to_json();
        answer["head"] = json!(source.head);
        answer["uncommitted_changes"] = json!(source.dirty.is_some());
        answer["estimate"] = estimate;
        answer["history_error"] = json!(read.err());
        answer["run"] = json!(run);
        // How many packages each production change reaches.
        for (file, rules) in plan.files.iter().enumerate() {
            for (at, rule) in rules.rules.iter().enumerate() {
                if let Rule::Package(package)
                | Rule::ReadBySource(package)
                | Rule::SharedCrates(package, _) = rule
                {
                    answer["files"][file]["rules"][at]["reaches"] =
                        json!(workspace.with_dependents([package].into_iter()));
                }
            }
        }
        return Ok(answer.to_string());
    }
    let mut lines = vec![format!(
        "{} files changed since {} (merge base with {base}){}",
        plan.changed,
        plan.merge_base.get(..10).unwrap_or(&plan.merge_base),
        if source.dirty.is_some() {
            ", with uncommitted changes"
        } else {
            ""
        }
    )];
    let mut covered = std::collections::BTreeMap::<&str, usize>::new();
    for file in &plan.files {
        for rule in &file.rules {
            if let Rule::Covered(package) = rule {
                *covered.entry(package).or_default() += 1;
                continue;
            }
            let mut line = format!("  {}: {}", file.path, rule.describe());
            if let Rule::Package(package)
            | Rule::ReadBySource(package)
            | Rule::SharedCrates(package, _) = rule
            {
                let reach = workspace.with_dependents([package].into_iter());
                line += &format!(" ({} of {} packages)", reach.len(), members.len());
            }
            lines.push(line);
        }
    }
    lines.extend(covered.iter().map(|(package, files)| {
        format!("  {files} more files in {package}, already selected with its dependents")
    }));
    if plan.files.len() < plan.changed {
        lines.push(format!(
            "  the other {} files were not examined: every test is selected",
            plan.changed - plan.files.len()
        ));
    }
    let Some(run) = run else {
        lines.push("selects no tests".into());
        return Ok(lines.join("\n"));
    };
    lines.push(match &plan.build {
        Some(packages) => format!(
            "builds tests of {} packages: {}",
            packages.len(),
            packages.iter().cloned().collect::<Vec<_>>().join(", ")
        ),
        None => "builds every package's tests".into(),
    });
    match read {
        Err(error) => lines.push(format!(
            "no estimate: the run history is unreadable: {error}"
        )),
        Ok(()) => {
            lines.push(format!(
                "selects {} known tests; {} of them have a recorded time, {:.1}s summed over parallel tests",
                estimate["known_tests"],
                estimate["summed_test_ms"]["tests"],
                estimate["summed_test_ms"]["ms"].as_f64().unwrap_or_default() / 1000.0
            ));
            let unknown: Vec<&str> = texts(&estimate["packages_without_history"]).collect();
            if !unknown.is_empty() {
                lines.push(format!("  no recorded tests in: {}", unknown.join(", ")));
            }
            lines.push(format!("  build: {}", cost(&estimate["test_build"])));
            lines.push(format!("  run: {}", cost(&estimate["test"])));
        }
    }
    lines.push(format!("next:\n  {run}"));
    Ok(lines.join("\n"))
}

pub(super) fn diagnostic_changes(changes: &Value, json: bool) -> String {
    if json {
        return changes.to_string();
    }
    let mut lines = vec![format!(
        "run {} to run {}: {} messages unchanged",
        changes["before"], changes["after"], changes["unchanged"]
    )];
    for (field, title) in [
        ("new", "new"),
        ("gone", "gone"),
        (
            "not_seen",
            "not seen, but the later build did not finish, so not known to be gone",
        ),
    ] {
        let Some(rows) = changes[field].as_array() else {
            continue;
        };
        lines.push(format!("{title}: {}", rows.len()));
        for row in rows {
            lines.push(format!(
                "  {} {}: {}{}",
                row["package"].as_str().unwrap_or_default(),
                row["file"].as_str().unwrap_or("no file"),
                row["message"].as_str().unwrap_or_default(),
                match row["count"].as_u64() {
                    Some(count) if count > 1 => format!(" ({count} times)"),
                    _ => String::new(),
                }
            ));
        }
    }
    lines.join("\n")
}

pub(super) fn reuse(answer: &Value, json: bool) -> String {
    if json {
        return answer.to_string();
    }
    let mut lines = vec![];
    if answer["reusable"] == true {
        lines.push(format!(
            "this exact scope passed in run {}",
            answer["passed_runs"][0]
        ));
    } else {
        lines.push("no earlier result covers this scope:".into());
        lines.extend(texts(&answer["refused"]).map(|reason| format!("  {reason}")));
    }
    for near in answer["near_misses"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  run {} ({}) differs in: {}",
            near["run"],
            near["status"].as_str().unwrap_or_default(),
            texts(&near["differs"]).collect::<Vec<_>>().join(", ")
        ));
    }
    lines.push(format!(
        "note: {}",
        answer["not_covered"].as_str().unwrap_or_default()
    ));
    lines.join("\n")
}

pub(super) fn unrun(answer: &Value, root: &Path, json: bool) -> String {
    const SAMPLE: usize = 10;
    const BINARIES: usize = 20;
    // A few tests spread over the list, the same ones for the same list.
    let not_run = answer["not_run"].as_array().map_or(&[][..], Vec::as_slice);
    let step = not_run.len().div_ceil(SAMPLE).max(1);
    let filter = not_run
        .iter()
        .step_by(step)
        .map(|test| {
            format!(
                "(binary_id(={}) & test(={}))",
                test["binary"].as_str().unwrap_or_default(),
                test["name"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join(" | ");
    let packages: BTreeSet<&str> = not_run
        .iter()
        .step_by(step)
        .filter_map(|test| test["binary"].as_str()?.split("::").next())
        .collect();
    let sample = (!not_run.is_empty()).then(|| {
        let packages: String = packages
            .iter()
            .map(|package| format!(" -p {package}"))
            .collect();
        format!(
            "{} test{packages} -E {}",
            crate::cargo::xtask(root),
            quote(&filter)
        )
    });
    if json {
        let mut answer = answer.clone();
        answer["sample"] = json!(sample);
        return answer.to_string();
    }
    let count = |field: &str| answer[field].as_array().map_or(0, Vec::len);
    let mut lines = vec![format!(
        "{} tests known from {} runs in {} days: {} did not run, {} are ignored",
        answer["tests"],
        answer["runs_read"],
        answer["days"],
        count("not_run"),
        count("ignored")
    )];
    let mut by_binary = std::collections::BTreeMap::<&str, usize>::new();
    for test in not_run {
        *by_binary
            .entry(test["binary"].as_str().unwrap_or_default())
            .or_default() += 1;
    }
    lines.extend(
        by_binary
            .iter()
            .take(BINARIES)
            .map(|(binary, count)| format!("  {binary}: {count} not run")),
    );
    if by_binary.len() > BINARIES {
        lines.push(format!(
            "  and {} more test binaries (--json lists every test)",
            by_binary.len() - BINARIES
        ));
    }
    lines.push(format!(
        "{} failures were missed by {} narrowed passing runs of the same source",
        count("missed_by_selection"),
        answer["narrowed_runs"]
    ));
    for test in answer["missed_by_selection"]
        .as_array()
        .into_iter()
        .flatten()
    {
        lines.push(format!(
            "  {} {}: failed in run {}, not selected by run {}",
            test["binary"].as_str().unwrap_or_default(),
            test["name"].as_str().unwrap_or_default(),
            test["failed_run"],
            test["narrowed_run"]
        ));
    }
    if let Some(sample) = sample {
        lines.push(format!("next:\n  {sample}  # run a sample of them"));
    }
    lines.join("\n")
}
