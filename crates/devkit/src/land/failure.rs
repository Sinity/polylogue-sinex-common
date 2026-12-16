//! A cone suggests which groups to stage next. It is never proof that a
//! particular head failed, or permission to merge an untested remainder.
use super::output;
use crate::{
    TestStatus, junit,
    run::RunTemp,
    select::{Selection, Tests, Workspace},
};
use std::{collections::BTreeSet, fs, path::Path, process::Command};

pub(super) struct Failure {
    pub summary: String,
    pub suspects: Vec<usize>,
}

pub(super) fn diagnose(
    job_id: u64,
    junit_path: Option<&Path>,
    base: &str,
    heads: &[String],
) -> Result<Failure, String> {
    let mut suspects = Vec::new();
    if let Some(path) = junit_path {
        let mut tests = Cases::new();
        match read_reports(path, &mut tests) {
            Ok(()) if !tests.is_empty() => {
                for (suite, name) in &tests {
                    eprintln!("land: failed test: {suite} {name}");
                }
                if heads.len() > 1 {
                    match attribute(Path::new("."), base, heads, &tests) {
                        Ok(indices) => suspects = indices,
                        Err(error) => eprintln!("land: no attribution: {error}"),
                    }
                }
            }
            Ok(()) => eprintln!("land: no failed tests recorded"),
            Err(error) => eprintln!("land: JUnit unavailable: {error}"),
        }
    }
    match failed_examples(job_id, output) {
        Ok(examples) if !examples.is_empty() => eprintln!("land: counterexamples:\n{examples}"),
        Ok(_) => {}
        Err(error) => eprintln!("land: local log unavailable: {error}"),
    }
    // The summary leaves the machine. Diagnostic text, test names and
    // filesystem paths belong only to the local job.
    Ok(Failure {
        summary: format!("Local check job {job_id} failed."),
        suspects,
    })
}

type Cases = BTreeSet<(String, String)>;

fn read_reports(path: &Path, tests: &mut Cases) -> Result<(), String> {
    let kind = fs::symlink_metadata(path)
        .map_err(|e| e.to_string())?
        .file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if entry.file_type().map_err(|e| e.to_string())?.is_dir()
                || path.extension().is_some_and(|ext| ext == "xml")
            {
                read_reports(&path, tests)?;
            }
        }
    } else if kind.is_file() {
        let xml = fs::read_to_string(path).map_err(|e| e.to_string())?;
        for test in junit::outcomes(&xml)? {
            if test.status == TestStatus::Failed {
                tests.insert((test.binary, test.name));
            }
        }
    } else {
        return Err("expected a JUnit file or directory".into());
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

// A task number can be reused, and another attempt can start. Bind
// continuations to the first page and carry partial lines across pages.
fn failed_examples(
    job_id: u64,
    mut read: impl FnMut(&mut Command) -> Result<String, String>,
) -> Result<String, String> {
    let mut preview = Examples::default();
    let mut partial = String::new();
    let mut offset = 0_u64;
    let mut selection = None;
    loop {
        let mut command = Command::new("agentctl");
        command.args([
            "job",
            "logs",
            &job_id.to_string(),
            "--json",
            "--offset",
            &offset.to_string(),
            "--limit",
            "1048576",
        ]);
        if let Some((id, attempt)) = &selection {
            command
                .arg("--job-id")
                .arg(id)
                .arg("--attempt")
                .arg(attempt);
        }
        let page: serde_json::Value =
            serde_json::from_str(&read(&mut command)?).map_err(|e| e.to_string())?;
        if page["available"] != true || page["offset"] != offset {
            return Err("log page unavailable".into());
        }
        partial.push_str(page["text"].as_str().ok_or("missing log text")?);
        if let Some(last) = partial.rfind('\n') {
            for line in partial[..=last].lines() {
                preview.line(line);
            }
            partial.drain(..=last);
        }
        if page["next_offset"].is_null() || preview.blocks.len() == 3 {
            preview.line(&partial);
            return Ok(preview.finish());
        }
        selection = Some((
            page["job_id"]
                .as_str()
                .ok_or("missing job identity")?
                .to_owned(),
            page["attempt"]
                .as_u64()
                .ok_or("missing job attempt")?
                .to_string(),
        ));
        offset = page["next_offset"]
            .as_u64()
            .filter(|&next| next > offset)
            .ok_or("invalid log continuation")?;
    }
}

// Bound the local preview. The whole input remains in the job log.
#[derive(Default)]
struct Examples {
    blocks: Vec<String>,
    current: String,
    indent: usize,
    count: usize,
}

impl Examples {
    fn finish(mut self) -> String {
        self.line("");
        self.blocks.join("\n")
    }
    fn line(&mut self, line: &str) {
        if self.blocks.len() == 3 {
            return;
        }
        let text = line.splitn(3, '\t').nth(2).unwrap_or(line);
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
        if self.count > 0 && (start || trimmed.is_empty() || trimmed.starts_with("successes:")) {
            if self.count > 40 {
                self.current
                    .push_str(&format!("... {} more lines\n", self.count - 40));
            }
            if !self.blocks.contains(&self.current) {
                self.blocks.push(std::mem::take(&mut self.current));
            }
            self.current.clear();
            self.count = 0;
        }
        let spaces = clean.len() - clean.trim_start_matches(' ').len();
        if start {
            self.indent = spaces;
        }
        if start || self.count > 0 {
            self.count += 1;
            if self.count <= 40 {
                self.current.push_str(&clean[self.indent.min(spaces)..]);
                self.current.push('\n');
            }
        }
    }
}

#[cfg(test)]
mod tests;
