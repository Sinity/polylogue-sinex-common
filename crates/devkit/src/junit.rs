//! Test outcomes from nextest's JUnit report, its stable machine-readable
//! output.
use crate::{TestStatus, run::TestOutcome};
use quick_xml::{Reader, events::Event};
use std::{collections::BTreeSet, fs, path::Path, time::Duration};

/// A binary ID without the suffix a repeated run (`--stress-count`) gives
/// each of its passes, which no filterset matches.
pub(crate) fn binary_id(reported: &str) -> &str {
    reported
        .split_once("@stress-")
        .map_or(reported, |(binary, _)| binary)
}

/// A failed test: its nextest binary ID and name.
pub(crate) type FailedTest = (String, String);

/// A package need not contain any tests to affect feature unification.
/// Carry the scope in the report itself. Other JUnit readers ignore XML
/// processing instructions. Cargo package names contain no whitespace.
pub(crate) fn record_packages<'a>(xml: &mut String, packages: impl Iterator<Item = &'a str>) {
    xml.push_str("\n<?devkit-packages");
    for package in packages {
        xml.push(' ');
        xml.push_str(package);
    }
    xml.push_str("?>\n");
}

#[derive(Default)]
pub(crate) struct Failures {
    pub tests: BTreeSet<FailedTest>,
    pub packages: BTreeSet<String>,
}

/// The tests that failed in the JUnit reports at `path`, a report or a
/// directory searched for them. A test that passed on a retry is flaky, not
/// failed.
pub(crate) fn failed(path: &Path) -> Result<Failures, String> {
    let mut failures = Failures::default();
    read_failed(path, &mut failures)?;
    Ok(failures)
}

fn read_failed(path: &Path, failures: &mut Failures) -> Result<(), String> {
    let kind = fs::symlink_metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if entry.file_type().map_err(|e| e.to_string())?.is_dir()
                || path.extension().is_some_and(|ext| ext == "xml")
            {
                read_failed(&path, failures)?;
            }
        }
    } else if kind.is_file() {
        let xml = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut packages = BTreeSet::new();
        let outcomes = parse(&xml, &mut packages)?;
        let mut failed = outcomes
            .into_iter()
            .filter(|t| t.status == TestStatus::Failed)
            .peekable();
        if failed.peek().is_some() {
            if !failures.tests.is_empty() && failures.packages != packages {
                return Err("failed tests belong to different package selections".into());
            }
            failures.packages = packages;
            failures
                .tests
                .extend(failed.map(|test| (binary_id(&test.binary).to_owned(), test.name)));
        }
    } else {
        return Err("expected a JUnit file or directory".into());
    }
    Ok(())
}

pub(crate) fn outcomes(xml: &str) -> Result<Vec<TestOutcome>, String> {
    parse(xml, &mut BTreeSet::new())
}

fn parse(xml: &str, packages: &mut BTreeSet<String>) -> Result<Vec<TestOutcome>, String> {
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut suite = String::new();
    let mut case: Option<Case> = None;
    let mut capture = false;
    let mut expected = None;
    let mut complete = false;
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Empty(e) if e.name().as_ref() == b"testsuites" => {
                expected = attribute(&e, b"tests").and_then(|value| value.parse::<usize>().ok());
                complete = true;
            }
            Event::Start(e) if e.name().as_ref() == b"testsuites" => {
                expected = attribute(&e, b"tests").and_then(|value| value.parse::<usize>().ok());
            }
            Event::End(e) if e.name().as_ref() == b"testsuites" => complete = true,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"testsuite" => {
                suite = attribute(&e, b"name").unwrap_or_default();
            }
            Event::Start(e) if e.name().as_ref() == b"testcase" => {
                case = Some(Case::new(&e));
            }
            Event::Empty(e) if e.name().as_ref() == b"testcase" => {
                out.push(Case::new(&e).finish(&suite));
            }
            Event::Start(e) | Event::Empty(e) => {
                if let Some(case) = case.as_mut() {
                    match e.name().as_ref() {
                        b"failure" | b"error" | b"rerunFailure" | b"rerunError" => {
                            case.failed = true
                        }
                        b"flakyFailure" | b"flakyError" => case.flaky = true,
                        b"skipped" => {
                            case.skipped = Some(match attribute(&e, b"message").as_deref() {
                                Some("Skipped: test does not match the run-ignored option") => {
                                    TestStatus::Ignored
                                }
                                Some(
                                    "Skipped: test does not match the provided expression filters"
                                    | "Skipped: test does not match the provided string filters"
                                    | "Skipped: test does not match the default filter"
                                    | "Skipped: test does not match the partition",
                                ) => TestStatus::Filtered,
                                _ => TestStatus::Skipped,
                            });
                        }
                        _ => {}
                    }
                    if let Some(message) = attribute(&e, b"message") {
                        case.output.push_str(&message);
                        case.output.push('\n');
                    }
                    // A failure element's body repeats the test's stderr, so
                    // only the captured streams are kept.
                    capture = matches!(e.name().as_ref(), b"system-out" | b"system-err");
                }
            }
            Event::End(e) if matches!(e.name().as_ref(), b"system-out" | b"system-err") => {
                capture = false;
            }
            Event::Text(text) if capture => {
                if let Some(case) = case.as_mut() {
                    case.output
                        .push_str(&text.decode().map_err(|e| e.to_string())?);
                }
            }
            // The reader reports `&lt;` and its like apart from the text.
            Event::GeneralRef(reference) if capture => {
                if let Some(case) = case.as_mut() {
                    let name = reference.decode().map_err(|e| e.to_string())?;
                    match reference.resolve_char_ref().map_err(|e| e.to_string())? {
                        Some(character) => case.output.push(character),
                        None => match quick_xml::escape::resolve_predefined_entity(&name) {
                            Some(text) => case.output.push_str(text),
                            None => case.output.push_str(&format!("&{name};")),
                        },
                    }
                }
            }
            Event::CData(text) if capture => {
                if let Some(case) = case.as_mut() {
                    case.output.push_str(&String::from_utf8_lossy(&text));
                }
            }
            Event::End(e) if e.name().as_ref() == b"testcase" => {
                if let Some(case) = case.take() {
                    out.push(case.finish(&suite));
                }
                capture = false;
            }
            Event::PI(pi) if complete && pi.target() == b"devkit-packages" => {
                let names = std::str::from_utf8(pi.content()).map_err(|e| e.to_string())?;
                packages.extend(names.split_whitespace().map(str::to_owned));
            }
            Event::Eof => {
                if !complete || case.is_some() || expected != Some(out.len()) {
                    return Err("missing, incomplete or inconsistent test cases".into());
                }
                return Ok(out);
            }
            _ => {}
        }
    }
}

struct Case {
    name: String,
    duration: Duration,
    failed: bool,
    flaky: bool,
    skipped: Option<TestStatus>,
    output: String,
}

impl Case {
    fn new(e: &quick_xml::events::BytesStart<'_>) -> Self {
        let seconds = attribute(e, b"time")
            .and_then(|t| t.parse::<f64>().ok())
            .unwrap_or(0.0);
        Self {
            name: attribute(e, b"name").unwrap_or_default(),
            duration: Duration::from_secs_f64(seconds.max(0.0)),
            failed: false,
            flaky: false,
            skipped: None,
            output: String::new(),
        }
    }

    fn finish(self, suite: &str) -> TestOutcome {
        let status = if self.failed {
            TestStatus::Failed
        } else if self.flaky {
            TestStatus::Flaky
        } else if let Some(skipped) = self.skipped {
            skipped
        } else {
            TestStatus::Passed
        };
        let keep = status != TestStatus::Passed && !self.output.is_empty();
        TestOutcome {
            binary: suite.to_owned(),
            name: self.name,
            status,
            duration: self.duration,
            output: keep.then_some(self.output),
        }
    }
}

/// When nextest began running tests, after listing them: the report's own
/// RFC 3339 timestamp.
#[cfg(feature = "history")]
pub(crate) fn started(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"testsuites" => {
                return attribute(&e, b"timestamp");
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

fn attribute(e: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)
        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
}

#[cfg(test)]
mod tests;
