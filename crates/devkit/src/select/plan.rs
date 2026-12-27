//! Why a diff selects its tests: the rule each changed file matched.
use super::{Selection, Tests};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// How one changed file selects tests; the module documentation of
/// [`super`] describes each rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// Manifests, locks, the flake and Cargo or nextest settings.
    WorkspaceSetting,
    /// A file no package owns and no narrower rule covers.
    OutsidePackages,
    /// Prose and hosted workflows no package's source names.
    NoTests,
    /// Tests of another package whose source names the file, or that it
    /// declares read it.
    ReadByTests(String, BTreeSet<String>),
    /// Another package's shared test source names the file: its own tests.
    ReadByTestSource(String),
    /// Another package's production source names the file: its tests and its
    /// dependents'.
    ReadBySource(String),
    /// A declared integration-test file: (package, binary).
    TestBinary(String, String),
    /// Only these test functions of the package changed.
    TestFunctions(String, BTreeSet<String>),
    /// Source compiled only into the package's own tests.
    TestSource(String),
    /// Any other file of a package: its tests and its dependents'.
    Package(String),
    /// A package that uses these changed crates of a linked checkout: its
    /// tests and its dependents'.
    SharedCrates(String, BTreeSet<String>),
    /// A linked checkout in which no crate that a package uses changed.
    NoConsumer,
    /// An earlier file already selected this package with its dependents.
    Covered(String),
}

impl Rule {
    pub(super) fn apply(&self, tests: &mut Tests) {
        match self {
            Self::WorkspaceSetting
            | Self::OutsidePackages
            | Self::NoTests
            | Self::NoConsumer
            | Self::Covered(_) => {}
            Self::ReadByTests(package, names) | Self::TestFunctions(package, names) => tests
                .functions
                .entry(package.clone())
                .or_default()
                .extend(names.iter().cloned()),
            Self::TestBinary(package, binary) => {
                tests.binaries.insert((package.clone(), binary.clone()));
            }
            Self::TestSource(package) | Self::ReadByTestSource(package) => {
                tests.packages.insert(package.clone());
            }
            Self::Package(package)
            | Self::ReadBySource(package)
            | Self::SharedCrates(package, _) => {
                tests.with_dependents.insert(package.clone());
            }
        }
    }

    /// The rule's stable name in JSON.
    pub fn name(&self) -> &'static str {
        match self {
            Self::WorkspaceSetting => "workspace-setting",
            Self::OutsidePackages => "outside-packages",
            Self::NoTests => "no-tests",
            Self::NoConsumer => "no-consumer",
            Self::ReadByTests(..) => "read-by-tests",
            Self::ReadByTestSource(_) => "read-by-test-source",
            Self::ReadBySource(_) => "read-by-source",
            Self::TestBinary(..) => "test-binary",
            Self::TestFunctions(..) => "test-functions",
            Self::TestSource(_) => "test-source",
            Self::Package(_) => "package",
            Self::SharedCrates(..) => "shared-crates",
            Self::Covered(_) => "covered",
        }
    }

    /// The package the rule selects tests of, if it is one package's.
    pub fn package(&self) -> Option<&str> {
        match self {
            Self::WorkspaceSetting | Self::OutsidePackages | Self::NoTests | Self::NoConsumer => {
                None
            }
            Self::ReadByTests(package, _)
            | Self::ReadByTestSource(package)
            | Self::ReadBySource(package)
            | Self::TestBinary(package, _)
            | Self::TestFunctions(package, _)
            | Self::TestSource(package)
            | Self::Package(package)
            | Self::SharedCrates(package, _)
            | Self::Covered(package) => Some(package),
        }
    }

    pub fn describe(&self) -> String {
        let list = |names: &BTreeSet<String>| names.iter().cloned().collect::<Vec<_>>().join(", ");
        match self {
            Self::WorkspaceSetting => "every test: workspace setting".into(),
            Self::OutsidePackages => "every test: no package owns this file".into(),
            Self::NoTests => "no tests: prose or a hosted workflow no test reads".into(),
            Self::NoConsumer => {
                "no tests: no linked crate that a package uses differs from the pinned commit"
                    .into()
            }
            Self::ReadByTests(package, names) => {
                format!("{package} tests that read it: {}", list(names))
            }
            Self::ReadByTestSource(package) => {
                format!("tests of {package}: its shared test source reads it")
            }
            Self::ReadBySource(package) => {
                format!("tests of {package} and its dependents: its source reads it")
            }
            Self::TestBinary(package, binary) => format!("test binary {package}::{binary}"),
            Self::TestFunctions(package, names) => {
                format!("only the changed tests of {package}: {}", list(names))
            }
            Self::TestSource(package) => {
                format!("tests of {package}: compiled only into its tests")
            }
            Self::Package(package) => format!("tests of {package} and its dependents"),
            Self::SharedCrates(package, crates) => {
                format!(
                    "tests of {package} and its dependents: it uses {}",
                    list(crates)
                )
            }
            Self::Covered(package) => {
                format!("{package} and its dependents, already selected by an earlier file")
            }
        }
    }

    fn to_json(&self) -> Value {
        let mut value = json!({"rule": self.name(), "package": self.package()});
        match self {
            Self::ReadByTests(_, names) | Self::TestFunctions(_, names) => {
                value["tests"] = json!(names);
            }
            Self::SharedCrates(_, crates) => value["crates"] = json!(crates),
            Self::TestBinary(_, binary) => value["binary"] = json!(binary),
            _ => {}
        }
        value
    }
}

/// A changed file and the rules it selected by: one, or several when tests
/// of other packages also read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRules {
    pub path: String,
    pub rules: Vec<Rule>,
}

impl FileRules {
    pub(super) fn new(path: &str, rules: Vec<Rule>) -> Self {
        Self {
            path: path.to_owned(),
            rules,
        }
    }
}

/// A selection with its reasons.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The commit compared against, and its merge base with the source.
    pub base: String,
    pub merge_base: String,
    /// How many files changed. `files` has fewer when one of them selected
    /// the workspace, which ends the examination.
    pub changed: usize,
    pub files: Vec<FileRules>,
    pub selection: Selection,
    /// The packages to build, or `None` for all.
    pub build: Option<BTreeSet<String>>,
    /// The packages changed in more than their tests, with every member that
    /// depends on them: the reach of nextest's `rdeps`.
    pub dependents: BTreeSet<String>,
    /// The nextest filterset, or `None` for every test.
    pub filter: Option<String>,
}

impl Plan {
    pub fn to_json(&self) -> Value {
        json!({
            "base": self.base,
            "merge_base": self.merge_base,
            "changed_files": self.changed,
            "files": self.files.iter().map(|file| json!({
                "path": file.path,
                "rules": file.rules.iter().map(Rule::to_json).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "workspace": self.selection == Selection::Workspace,
            "packages": self.build,
            "with_dependents": self.dependents,
            "filter": self.filter,
        })
    }

    /// Whether the plan selects a test, as nextest applies its filterset.
    pub fn selects(&self, binary: &str, name: &str) -> bool {
        let tests = match &self.selection {
            Selection::Workspace => return true,
            Selection::Tests(tests) => tests,
        };
        let (package, target) = binary.split_once("::").unwrap_or((binary, ""));
        self.dependents.contains(package)
            || tests.packages.contains(package)
            || tests
                .binaries
                .contains(&(package.to_owned(), target.to_owned()))
            || tests
                .functions
                .get(package)
                .is_some_and(|names| names.iter().any(|part| name.contains(part)))
    }
}
