//! A cone suggests which groups to stage next. It is never proof that a
//! particular head failed, or permission to merge an untested remainder.
use super::{cmd, output};
use crate::{
    TestStatus, junit,
    run::RunTemp,
    select::{Selection, Tests, Workspace},
};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

pub(super) struct Failure {
    pub summary: String,
    pub suspects: Vec<usize>,
}

pub(super) fn diagnose(
    repo: &str,
    run: u64,
    attempt: u64,
    base: &str,
    heads: &[String],
) -> Result<Failure, String> {
    let number = run.to_string();
    let view = || {
        let mut command = Command::new("gh");
        command.args([
            "run",
            "view",
            &number,
            "-R",
            repo,
            "--attempt",
            &attempt.to_string(),
        ]);
        command
    };
    let jobs = output(view().args([
        "--json",
        "jobs",
        "--jq",
        r#"[.jobs[] | select(.conclusion == "failure" or .conclusion == "cancelled" or .conclusion == "timed_out") | .name] | join(", ")"#,
    ]))?;
    let mut summary = format!("Failed jobs: {}", jobs.trim());
    let mut suspects = Vec::new();
    match reports(repo, &number, attempt) {
        Ok(tests) if !tests.is_empty() => {
            for (suite, name) in &tests {
                summary.push_str(&format!("\n- {suite} {name}"));
            }
            if heads.len() > 1 {
                match attribute(Path::new("."), base, heads, &tests) {
                    Ok(indices) => suspects = indices,
                    Err(error) => eprintln!("land: no attribution: {error}"),
                }
            }
        }
        Ok(_) => summary.push_str("\nNo failed tests recorded."),
        Err(error) => {
            eprintln!("land: JUnit unavailable: {error}");
            summary.push_str("\nJUnit unavailable.");
        }
    }
    match failed_examples(view()) {
        Ok(examples) if !examples.is_empty() => {
            summary.push_str("\n\nCounterexamples:\n\n");
            for line in examples.lines() {
                summary.push_str(&format!("    {line}\n"));
            }
        }
        Ok(_) => {}
        Err(error) => eprintln!("land: failed-job log unavailable: {error}"),
    }
    // Leave space in the GitHub comment for the head marker, evidence
    // link and reproduction command, even for very large generated cases.
    if summary.len() > 60_000 {
        summary.truncate(summary.floor_char_boundary(60_000));
        summary.push_str("\n… See the linked run for the rest.");
    }
    Ok(Failure { summary, suspects })
}

type Cases = BTreeSet<(String, String)>;

fn reports(repo: &str, run: &str, attempt: u64) -> Result<Cases, String> {
    // Artifact names are shared across attempts. A partial rerun may leave
    // a mix of old and new shards, even after a successful download.
    if attempt != 1 {
        return Err("cannot bind reports to a rerun".into());
    }
    let temp = RunTemp::new()?;
    output(
        Command::new("gh")
            .args(["run", "download", run, "-R", repo, "-p", "junit-*", "-D"])
            .arg(temp.path()),
    )?;
    if cmd(
        "gh",
        &[
            "api",
            &format!("repos/{repo}/actions/runs/{run}"),
            "--jq",
            ".run_attempt",
        ],
    )? != "1"
    {
        return Err("run changed while reading reports".into());
    }
    let mut tests = Cases::new();
    read_reports(temp.path(), &mut tests)?;
    Ok(tests)
}

fn read_reports(dir: &Path, tests: &mut Cases) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let path = entry.path();
        if kind.is_dir() {
            read_reports(&path, tests)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "xml") {
            let xml = fs::read_to_string(path).map_err(|e| e.to_string())?;
            for test in junit::outcomes(&xml)? {
                if test.status == TestStatus::Failed {
                    tests.insert((test.binary, test.name));
                }
            }
        }
    }
    Ok(())
}

// Reuse the same source-aware selector as local checks. A shared clone
// borrows objects, never the controller's index, files, or local changes.
fn attribute(
    source: &Path,
    base: &str,
    heads: &[String],
    tests: &Cases,
) -> Result<Vec<usize>, String> {
    let temp = RunTemp::new()?;
    let root = temp.path().join("checkout");
    output(
        Command::new("git")
            .args(["clone", "--quiet", "--shared", "--no-checkout", "--"])
            .arg(source)
            .arg(&root),
    )?;
    let mut covered = BTreeSet::new();
    let mut suspects = Vec::new();
    for (index, head) in heads.iter().enumerate() {
        output(
            Command::new("git")
                .current_dir(&root)
                .args(["checkout", "--quiet", "--detach", head]),
        )?;
        let workspace = Workspace::read(&root)?;
        let selection = workspace.changed(base)?;
        let packages = match &selection {
            Selection::Workspace => None,
            Selection::Tests(tests) => workspace.packages_to_build(&Selection::Tests(Tests {
                with_dependents: tests.with_dependents.clone(),
                packages: tests.packages.clone(),
                ..Tests::default()
            })),
        };
        let mut affected = false;
        for case in tests {
            if matches_case(&selection, packages.as_ref(), case) {
                covered.insert(case);
                affected = true;
            }
        }
        if affected {
            suspects.push(index);
        }
    }
    // Union, not intersection: two independent failures may point at two
    // different heads. An unexplained failure prevents narrowing the batch.
    if covered.len() != tests.len() {
        suspects.clear();
    }
    Ok(suspects)
}

fn matches_case(
    selection: &Selection,
    packages: Option<&BTreeSet<String>>,
    (suite, name): &(String, String),
) -> bool {
    let Selection::Tests(tests) = selection else {
        return true;
    };
    let (package, binary) = suite.split_once("::").unwrap_or((suite, ""));
    packages.is_some_and(|set| set.contains(package))
        || tests
            .binaries
            .iter()
            .any(|(p, b)| p == package && b == binary)
        || tests
            .functions
            .get(package)
            .is_some_and(|names| names.iter().any(|n| name.contains(n)))
}

// Keep the original log linked from the comment. Bound the quoted preview
// and report omitted lines, since generated property inputs can be huge.
fn failed_examples(mut view: Command) -> io::Result<String> {
    let mut child = view.arg("--log-failed").stdout(Stdio::piped()).spawn()?;
    let examples = counterexamples(BufReader::new(child.stdout.take().expect("piped stdout")));
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!("gh run view: {status}")));
    }
    examples
}

fn counterexamples(log: impl BufRead) -> io::Result<String> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut indent = 0;
    let mut count = 0;
    for line in log.lines().chain([Ok(String::new())]) {
        let line = line?;
        if blocks.len() == 3 {
            // Drain stdout so gh can finish and report its exit status.
            continue;
        }
        let text = line.splitn(3, '\t').nth(2).unwrap_or(&line);
        let text = text
            .split_once("Z ")
            .filter(|(date, _)| {
                date.contains('T') && date.starts_with(|c: char| c.is_ascii_digit())
            })
            .map_or(text, |(_, body)| body);
        let mut clean = String::new();
        for (i, part) in text.split("\x1b[").enumerate() {
            clean.push_str(if i == 0 {
                part
            } else {
                part.split_once('m').map_or(part, |(_, body)| body)
            });
        }
        let trimmed = clean.trim_start();
        let start =
            trimmed.contains("minimal failing input") || trimmed.contains("Falsifying example");
        if count > 0 && (start || trimmed.is_empty() || trimmed.starts_with("successes:")) {
            if count > 40 {
                current.push_str(&format!("... {} more lines\n", count - 40));
            }
            if !blocks.contains(&current) {
                blocks.push(std::mem::take(&mut current));
            }
            current.clear();
            count = 0;
        }
        let spaces = clean.len() - clean.trim_start_matches(' ').len();
        if start {
            indent = spaces;
        }
        if start || count > 0 {
            count += 1;
            if count <= 40 {
                current.push_str(&clean[indent.min(spaces)..]);
                current.push('\n');
            }
        }
    }
    Ok(blocks.join("\n"))
}

#[cfg(test)]
mod tests;
