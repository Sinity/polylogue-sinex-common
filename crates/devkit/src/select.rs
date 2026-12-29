//! Tests affected by a diff against a base: which packages' tests run, with or
//! without their reverse dependencies, which integration-test binaries and
//! which named tests, and which packages must be built to run them.
//!
//! Each changed file selects by the narrowest rule that holds for it:
//! workspace settings select everything; a file that a package declares its
//! tests read selects those tests; other Markdown outside packages selects
//! nothing; any other file outside packages selects everything. Wherever a
//! file is, it also selects the tests of other packages whose sources name it.
//! Inside a package, a
//! Cargo-declared integration-test file selects its binary; a change confined
//! to test functions selects those tests; a change to test-only source (a
//! module compiled only under `cfg(test)`, or a file under the package's
//! `tests/` directory) selects the package's own tests; anything else selects
//! the package and its reverse dependencies. While the shared crates are
//! linked to a local checkout, a member that uses one that differs from the
//! pinned commit is selected like a changed package.
mod functions;
mod linked;
mod plan;
mod readers;

use crate::{Tree, junit::FailedTest, local_link::COMMON_PATCH_FILE};
use linked::Linked;
pub use plan::{FileRules, Plan, Rule};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    process::Command,
};

/// What a change is compared with unless the caller names something else.
const DEFAULT_BASE: &str = "origin/master";

/// The tests a diff affects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// Every test in the workspace: a change no narrower rule covers.
    Workspace,
    /// These tests; none when empty.
    Tests(Tests),
}

/// Tests selected within the workspace. A package named in one field is
/// removed from the narrower fields after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tests {
    /// Packages whose tests run together with every package that depends on
    /// them (nextest's `rdeps`).
    pub with_dependents: BTreeSet<String>,
    /// Packages whose own tests run: only their test-only source changed.
    pub packages: BTreeSet<String>,
    /// Cargo-declared integration-test binaries, as (package, binary).
    pub binaries: BTreeSet<(String, String)>,
    /// Tests selected by name within a package, matched as nextest's
    /// `test(name)`.
    pub functions: BTreeMap<String, BTreeSet<String>>,
}

impl Tests {
    pub fn is_empty(&self) -> bool {
        self.with_dependents.is_empty()
            && self.packages.is_empty()
            && self.binaries.is_empty()
            && self.functions.is_empty()
    }

    fn normalize(&mut self) {
        let Self {
            with_dependents,
            packages,
            binaries,
            functions,
        } = self;
        packages.retain(|package| !with_dependents.contains(package));
        let covered =
            |package: &String| with_dependents.contains(package) || packages.contains(package);
        binaries.retain(|(package, _)| !covered(package));
        functions.retain(|package, _| !covered(package));
    }
}

impl Selection {
    /// Whether no test is selected, so a run needs no build.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Tests(tests) if tests.is_empty())
    }

    /// The nextest filterset, or `None` for the whole workspace.
    pub fn filterset(&self) -> Option<String> {
        let tests = match self {
            Self::Workspace => return None,
            Self::Tests(tests) if tests.is_empty() => return Some("none()".to_owned()),
            Self::Tests(tests) => tests,
        };
        let terms = tests
            .with_dependents
            .iter()
            .map(|package| format!("rdeps(={package})"))
            .chain(
                tests
                    .packages
                    .iter()
                    .map(|package| format!("package(={package})")),
            )
            .chain(
                tests
                    .binaries
                    .iter()
                    .map(|(package, binary)| format!("(package(={package}) & binary(={binary}))")),
            )
            .chain(tests.functions.iter().map(|(package, names)| {
                format!(
                    "(package(={package}) & ({}))",
                    names
                        .iter()
                        .map(|name| format!("test({name})"))
                        .collect::<Vec<_>>()
                        .join(" | ")
                )
            }));
        Some(terms.collect::<Vec<_>>().join(" | "))
    }
}

/// A workspace member, as `cargo metadata` describes it.
#[derive(Debug, Clone)]
struct Package {
    name: String,
    directory: PathBuf,
    /// Cargo-declared integration-test targets: name and source file.
    tests: Vec<(String, PathBuf)>,
    /// Every target's root source file (library, binaries, tests, ...).
    roots: Vec<PathBuf>,
    /// Workspace members this package depends on, of any dependency kind.
    dependencies: BTreeSet<String>,
    /// Files outside the package, declared under
    /// `[package.metadata.devkit.read-by-tests]`, that no other tests read
    /// than these and those whose sources name the file.
    read_by_tests: Vec<(PathBuf, BTreeSet<String>)>,
    /// Packages this one takes from Git repositories, of any dependency kind.
    git_dependencies: BTreeSet<String>,
}

/// The workspace's members and their dependencies on each other.
#[derive(Debug, Clone)]
pub struct Workspace {
    root: PathBuf,
    packages: Vec<Package>,
}

/// One comparison and the paths it changed. Product checks and the test
/// selector can consume the same observation without resolving the ref again.
pub struct Changes {
    root: PathBuf,
    source: Tree,
    base: String,
    merge_base: String,
    files: Vec<String>,
    linked: Option<Linked>,
}

impl Changes {
    /// Compare the observed source against the merge base with `reference`.
    /// The source includes local changes, if any.
    pub fn capture(root: &Path, reference: &str, source: &Tree) -> Result<Self, String> {
        let root = root
            .canonicalize()
            .map_err(|error| format!("{}: {error}", root.display()))?;
        let head = source
            .head
            .as_deref()
            .filter(|_| source.git_tree.is_some())
            .ok_or("source revision could not be observed")?;
        let base = git(
            &root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{reference}^{{commit}}"),
            ],
        )?
        .trim()
        .to_owned();
        let merge_base = git(&root, &["merge-base", head, &base])?.trim().to_owned();
        let mut files = changed_since(&root, &merge_base)?;
        // Git ignores a link to a local checkout of the shared crates, whose
        // changes no path here names.
        let linked = Linked::capture(&root)?;
        if linked.is_some() {
            files.push(COMMON_PATCH_FILE.into());
        }
        let changes = Self {
            root,
            source: source.clone(),
            base,
            merge_base,
            files,
            linked,
        };
        changes.verify_source()?;
        Ok(changes)
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn merge_base(&self) -> &str {
        &self.merge_base
    }

    pub fn files(&self) -> &[String] {
        &self.files
    }

    pub(crate) fn verify_source(&self) -> Result<(), String> {
        if Tree::observe(&self.root) != self.source {
            return Err("checkout changed while selecting affected checks".into());
        }
        self.linked.as_ref().map_or(Ok(()), Linked::verify_source)
    }
}

impl Workspace {
    /// Reads the members of the workspace at `root` through `cargo metadata`.
    pub fn read(root: &Path) -> Result<Self, String> {
        let root = root
            .canonicalize()
            .map_err(|error| format!("{}: {error}", root.display()))?;
        let packages = packages(&root)?;
        Ok(Self { root, packages })
    }

    /// The landing worker has a clean clone of the exact staged commit.
    /// Its inputs also include sources that embed changed data.
    #[cfg(feature = "cli")]
    pub(crate) fn packages_for_inputs(
        &self,
        base: &str,
        inputs: &[String],
    ) -> Result<Option<BTreeSet<String>>, String> {
        let (selection, _) = select_files(&self.root, inputs, &self.packages, base)?;
        Ok(self.build_scope(&selection).0)
    }

    /// Compute the selection and explain the rule that selected each file.
    pub fn plan(&self, changes: &Changes) -> Result<Plan, String> {
        if self.root != changes.root {
            return Err("changed paths belong to a different checkout".into());
        }
        let linked = changes
            .linked
            .as_ref()
            .and_then(|linked| linked.consumers(&self.packages));
        let mut names = changes.files().to_vec();
        names.retain(|name| linked.is_none() || name != COMMON_PATCH_FILE);
        let (mut selection, mut files) =
            select_files(&self.root, &names, &self.packages, changes.merge_base())?;
        if let (Some(linked), Selection::Tests(tests)) = (linked, &mut selection) {
            for rule in &linked.rules {
                rule.apply(tests);
            }
            tests.normalize();
            files.push(linked);
        }
        changes.verify_source()?;
        let (build, dependents) = self.build_scope(&selection);
        Ok(Plan {
            base: changes.base().to_owned(),
            merge_base: changes.merge_base().to_owned(),
            changed: changes.files().len(),
            build,
            dependents,
            filter: selection.filterset(),
            selection,
            files,
        })
    }

    /// Check the declared input readers against a complete test inventory
    /// for each listed package. A narrowed run may omit entire packages.
    /// Include ignored and filtered cases, which are still real tests.
    pub fn check_input_readers(&self, tests: &[crate::TestOutcome]) -> Result<(), String> {
        for package in &self.packages {
            if package.read_by_tests.is_empty() {
                continue;
            }
            let names: Vec<_> = tests
                .iter()
                .filter(|test| test.binary.split("::").next() == Some(package.name.as_str()))
                .map(|test| test.name.as_str())
                .collect();
            if names.is_empty() {
                continue;
            }
            for (path, readers) in &package.read_by_tests {
                for reader in readers {
                    if !names.iter().any(|name| name.contains(reader)) {
                        return Err(format!(
                            "{}: {} declares a reader matching no test: {reader}",
                            package.name,
                            path.display()
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Workspace member names and their direct workspace dependencies.
    pub fn members(&self) -> impl Iterator<Item = (&str, &BTreeSet<String>)> {
        self.packages
            .iter()
            .map(|package| (package.name.as_str(), &package.dependencies))
    }

    /// The packages whose test targets must be built to run `selection`,
    /// or `None` for every package. A package selected with its dependents
    /// brings every member that depends on it, directly or through others.
    fn build_scope(&self, selection: &Selection) -> (Option<BTreeSet<String>>, BTreeSet<String>) {
        let Selection::Tests(tests) = selection else {
            return (None, BTreeSet::new());
        };
        let mut build: BTreeSet<String> = tests
            .packages
            .iter()
            .cloned()
            .chain(tests.binaries.iter().map(|(package, _)| package.clone()))
            .chain(tests.functions.keys().cloned())
            .collect();
        let dependents = self.with_dependents(tests.with_dependents.iter());
        build.extend(dependents.iter().cloned());
        (Some(build), dependents)
    }

    /// The named packages and every member that depends on one of them,
    /// directly or through others.
    pub fn with_dependents<'a>(
        &'a self,
        packages: impl Iterator<Item = &'a String>,
    ) -> BTreeSet<String> {
        let mut pending: Vec<&String> = packages.collect();
        let mut reached = BTreeSet::new();
        while let Some(package) = pending.pop() {
            if !reached.insert(package.clone()) {
                continue;
            }
            pending.extend(
                self.packages
                    .iter()
                    .filter(|member| member.dependencies.contains(package))
                    .map(|member| &member.name),
            );
        }
        reached
    }
}

/// The tests affected by changes since the merge base with `base`.
pub fn changed(root: &Path, base: &str) -> Result<Selection, String> {
    Ok(Comparison::capture(root, base, &Tree::observe(root))?
        .plan
        .selection)
}

/// What `files` select among `packages`, changed since `base`.
fn select_files(
    root: &Path,
    files: &[String],
    packages: &[Package],
    base: &str,
) -> Result<(Selection, Vec<FileRules>), String> {
    let paths: Vec<PathBuf> = files.iter().map(|file| lexical(&root.join(file))).collect();
    let readers = readers::of(root, packages, &paths)?;
    let result = trace(root, files, packages, &readers, |file, package| {
        functions::changed_tests(root, base, file, package)
    });
    // proc-macro2 keeps the text of every file parsed on this thread. The
    // selection holds no spans, and the landing queue selects for hours.
    proc_macro2::extra::invalidate_current_thread_spans();
    Ok(result)
}

/// The files of the working copy at `root` that differ from `commit`.
fn changed_since(root: &Path, commit: &str) -> Result<Vec<String>, String> {
    let mut files = paths(&git(
        root,
        &["diff", "--no-renames", "--name-only", "-z", commit, "--"],
    )?);
    files.extend(paths(&git(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?));
    Ok(files)
}

fn paths(output: &str) -> Vec<String> {
    output
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `a/b/../c` as `a/c`, without touching the filesystem: a declared file may
/// have been deleted.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Selects the tests for `files`, with the rules each file selected by.
/// `readers` holds the rules of packages that read a file outside them.
/// `changed_tests` names the test functions a change to a package's Rust file
/// is confined to, when it is. Once a file selects the workspace the others
/// are not examined and have no entry.
fn trace(
    root: &Path,
    files: &[String],
    packages: &[Package],
    readers: &BTreeMap<PathBuf, Vec<Rule>>,
    changed_tests: impl Fn(&str, &Package) -> Option<BTreeSet<String>>,
) -> (Selection, Vec<FileRules>) {
    // Workspace settings decide before any file is read.
    let settings: Vec<FileRules> = files
        .iter()
        .filter(|file| {
            matches!(
                file.as_str(),
                "Cargo.toml" | "Cargo.lock" | "flake.nix" | "flake.lock"
            ) || [".config/", ".cargo/"]
                .iter()
                .any(|prefix| file.starts_with(prefix))
        })
        .map(|file| FileRules::new(file, vec![Rule::WorkspaceSetting]))
        .collect();
    if !settings.is_empty() {
        return (Selection::Workspace, settings);
    }
    let mut tests = Tests::default();
    let mut traced = Vec::new();
    for file in files {
        let path = lexical(&root.join(file));
        let mut rules = Vec::new();
        for package in packages {
            for (declared, names) in &package.read_by_tests {
                if path.starts_with(declared) {
                    rules.push(Rule::ReadByTests(package.name.clone(), names.clone()));
                }
            }
        }
        let declared = !rules.is_empty();
        rules.extend(readers.get(&path).into_iter().flatten().cloned());
        let owner = packages
            .iter()
            .filter(|p| path.starts_with(&p.directory))
            .max_by_key(|p| p.directory.components().count());
        if let Some(package) = owner {
            let name = package.name.clone();
            // A production edit already covers every test in this package.
            // Readers in other packages are already in `rules`.
            rules.push(if tests.with_dependents.contains(&name) {
                Rule::Covered(name)
            } else if let Some((binary, _)) =
                package.tests.iter().find(|(_, source)| *source == path)
            {
                Rule::TestBinary(name, binary.clone())
            } else if let Some(names) = changed_tests(file, package) {
                Rule::TestFunctions(name, names)
            } else if test_only(package, &path) {
                Rule::TestSource(name)
            } else {
                Rule::Package(name)
            });
        } else if path.extension().is_some_and(|extension| extension == "md")
            || path.starts_with(root.join(".github"))
        {
            // Prose and hosted workflows change no local test's outcome
            // unless its package reads them.
            if rules.is_empty() {
                rules.push(Rule::NoTests);
            }
        } else {
            // A script or a data file can matter where no source names it,
            // unless a package declares who reads it.
            if !declared {
                return (
                    Selection::Workspace,
                    vec![FileRules::new(file, vec![Rule::OutsidePackages])],
                );
            }
        }
        for rule in &rules {
            rule.apply(&mut tests);
        }
        traced.push(FileRules::new(file, rules));
    }
    tests.normalize();
    (Selection::Tests(tests), traced)
}

/// Whether `path` is compiled only into its package's own tests, so no
/// dependent can see it: a file under the package's `tests/` directory, or a
/// Rust module whose declaration, or an enclosing module's, carries
/// `cfg(test)` (or the file says `#![cfg(test)]`). A file whose name a
/// `#[path]` value or an `include!` names anywhere in the package is not
/// recognised, since its includer may be production code.
fn test_only(package: &Package, path: &Path) -> bool {
    if path.extension().is_none_or(|extension| extension != "rs") {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // Only a candidate test module needs the package-wide include scan.
    (path.starts_with(package.directory.join("tests")) || under_cfg_test(package, path, 0))
        && named_in_strings(&package.directory, file_name) == Some(false)
}

fn under_cfg_test(package: &Package, path: &Path, depth: usize) -> bool {
    // Module trees are shallow; the bound only stops a cycle of symlinks.
    if depth > 64 || package.roots.iter().any(|root| root == path) {
        return parse(path).is_some_and(|file| cfg_test(&file.attrs));
    }
    let Some(file) = parse(path) else {
        return false;
    };
    if cfg_test(&file.attrs) {
        return true;
    }
    let (Some(stem), Some(parent)) = (
        path.file_stem().and_then(|stem| stem.to_str()),
        path.parent(),
    ) else {
        return false;
    };
    // `dir/name.rs` and `dir/name/mod.rs` are both module `name` of `dir`.
    let (name, directory) = if stem == "mod" {
        match (
            parent.file_name().and_then(|name| name.to_str()),
            parent.parent(),
        ) {
            (Some(name), Some(directory)) => (name, directory),
            _ => return false,
        }
    } else {
        (stem, parent)
    };
    // A crate root or `mod.rs` declares modules beside it; any other file
    // `dir.rs` declares them in `dir/`.
    let mut parents: Vec<PathBuf> = package
        .roots
        .iter()
        .filter(|root| root.parent() == Some(directory))
        .cloned()
        .collect();
    parents.push(directory.join("mod.rs"));
    let sibling = directory.with_extension("rs");
    if !package.roots.contains(&sibling) {
        parents.push(sibling);
    }
    for parent in parents.iter().filter(|parent| parent.as_path() != path) {
        let Some(source) = parse(parent) else {
            continue;
        };
        for item in &source.items {
            let syn::Item::Mod(module) = item else {
                continue;
            };
            if module.ident != name
                || module.content.is_some()
                || module.attrs.iter().any(|attr| attr.path().is_ident("path"))
            {
                continue;
            }
            return cfg_test(&module.attrs) || under_cfg_test(package, parent, depth + 1);
        }
    }
    false
}

fn parse(path: &Path) -> Option<syn::File> {
    syn::parse_file(&std::fs::read_to_string(path).ok()?).ok()
}

/// `cfg(test)`, or `cfg(all(test, ...))`, among the attributes.
fn cfg_test(attrs: &[syn::Attribute]) -> bool {
    fn requires_test(meta: &syn::Meta) -> bool {
        match meta {
            syn::Meta::Path(path) => path.is_ident("test"),
            syn::Meta::List(list) if list.path.is_ident("all") => list
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|items| items.iter().any(requires_test)),
            _ => false,
        }
    }
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| requires_test(&meta))
    })
}

/// Whether any Rust source of the package names `file_name` at the end of a
/// `path = "..."` attribute value or in an `include!`, `include_str!` or
/// `include_bytes!` argument. `None` when a source cannot be read.
fn named_in_strings(directory: &Path, file_name: &str) -> Option<bool> {
    use proc_macro2::{TokenStream, TokenTree};
    fn names(literal: &TokenTree, file_name: &str) -> bool {
        let TokenTree::Literal(literal) = literal else {
            return false;
        };
        let text = literal.to_string();
        text.contains('"')
            && text
                .trim_end_matches('#')
                .trim_end_matches('"')
                .ends_with(file_name)
    }
    fn any_literal(tokens: TokenStream, file_name: &str) -> bool {
        tokens.into_iter().any(|token| match &token {
            TokenTree::Group(group) => any_literal(group.stream(), file_name),
            other => names(other, file_name),
        })
    }
    fn walk(tokens: TokenStream, file_name: &str) -> bool {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        tokens.iter().enumerate().any(|(index, token)| match token {
            TokenTree::Group(group) => walk(group.stream(), file_name),
            TokenTree::Ident(ident) if ident == "path" => {
                matches!(tokens.get(index + 1), Some(TokenTree::Punct(p)) if p.as_char() == '=')
                    && tokens
                        .get(index + 2)
                        .is_some_and(|value| names(value, file_name))
            }
            TokenTree::Ident(ident)
                if ident == "include" || ident == "include_str" || ident == "include_bytes" =>
            {
                matches!(tokens.get(index + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
                    && matches!(tokens.get(index + 2), Some(TokenTree::Group(group)) if any_literal(group.stream(), file_name))
            }
            _ => false,
        })
    }
    let mut found = false;
    functions::each_source(directory, &mut |tokens| {
        found |= walk(tokens, file_name);
    })?;
    Some(found)
}

fn packages(root: &Path) -> Result<Vec<Package>, String> {
    let metadata = crate::cargo_metadata(root, &["--locked", "--no-deps"])?;
    let members = metadata["workspace_members"]
        .as_array()
        .ok_or("cargo metadata has no workspace members")?;
    let packages: Vec<&Value> = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata has no packages")?
        .iter()
        .filter(|p| members.contains(&p["id"]))
        .collect();
    let names: BTreeSet<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();
    packages
        .iter()
        .map(|p| {
            let name = p["name"].as_str().ok_or("package has no name")?;
            let directory = Path::new(
                p["manifest_path"]
                    .as_str()
                    .ok_or("package has no manifest path")?,
            )
            .parent()
            .ok_or("manifest has no parent")?
            .to_owned();
            let targets = p["targets"].as_array().ok_or("package has no targets")?;
            let mut tests = Vec::new();
            let mut roots = Vec::new();
            for target in targets {
                let source = PathBuf::from(
                    target["src_path"]
                        .as_str()
                        .ok_or("target has no source path")?,
                );
                if target["kind"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|kind| kind == "test"))
                {
                    let test = target["name"].as_str().ok_or("test target has no name")?;
                    tests.push((test.to_owned(), source.clone()));
                }
                roots.push(source);
            }
            // A dependency on another member is a path dependency; it may be
            // renamed, so the package name decides.
            let dependencies = p["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|dependency| !dependency["path"].is_null())
                .filter_map(|dependency| dependency["name"].as_str())
                .filter(|dependency| names.contains(dependency) && *dependency != name)
                .map(str::to_owned)
                .collect();
            let read_by_tests = match &p["metadata"]["devkit"]["read-by-tests"] {
                Value::Null => Vec::new(),
                Value::Object(files) => files
                    .iter()
                    .map(|(file, names)| {
                        let names = names
                            .as_array()
                            .and_then(|names| {
                                names
                                    .iter()
                                    .map(|name| name.as_str().map(str::to_owned))
                                    .collect::<Option<BTreeSet<_>>>()
                            })
                            .filter(|names| !names.is_empty())
                            .ok_or_else(|| {
                                format!("{name}: read-by-tests.\"{file}\" must list test names")
                            })?;
                        Ok((lexical(&directory.join(file)), names))
                    })
                    .collect::<Result<_, String>>()?,
                _ => {
                    return Err(format!(
                        "{name}: package.metadata.devkit.read-by-tests must be a table"
                    ));
                }
            };
            let git_dependencies = p["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|dependency| {
                    dependency["source"]
                        .as_str()
                        .is_some_and(|source| source.starts_with("git+"))
                })
                .filter_map(|dependency| dependency["name"].as_str())
                .map(str::to_owned)
                .collect();
            Ok(Package {
                name: name.to_owned(),
                directory,
                tests,
                roots,
                dependencies,
                read_by_tests,
                git_dependencies,
            })
        })
        .collect()
}

/// What a merge check adds to every test step of a product's check: the
/// base whose changes select the tests, and reports whose failed tests are
/// the only ones to run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Narrowing {
    /// Select as `--base` does, unless the step chose its own comparison.
    pub base: Option<String>,
    /// JUnit reports, a file or a directory, of an earlier run.
    pub rerun: Option<PathBuf>,
    /// The failed tests of the run `--failed` named.
    pub failed: Option<BTreeSet<FailedTest>>,
}

/// One resolved comparison, including the inventory that supplied its rules.
pub struct Comparison {
    pub workspace: Workspace,
    pub changes: Changes,
    pub plan: Plan,
}

impl Comparison {
    /// Resolve a workspace selection against the candidate, before the
    /// base can add or remove members.
    pub(crate) fn build_packages(&self) -> impl Iterator<Item = &str> {
        let build = &self.plan.build;
        self.workspace
            .members()
            .map(|(name, _)| name)
            .filter(move |name| build.as_ref().is_none_or(|scope| scope.contains(*name)))
    }

    pub(crate) fn capture(root: &Path, base: &str, source: &Tree) -> Result<Self, String> {
        let changes = Changes::capture(root, base, source)?;
        let workspace = Workspace::read(root)?;
        let plan = workspace.plan(&changes)?;
        Ok(Self {
            workspace,
            changes,
            plan,
        })
    }
}

/// The arguments a nextest step runs with.
pub(crate) struct Narrowed {
    pub args: Vec<String>,
    /// No tests remain selected, so the run needs no build.
    pub unchanged: bool,
    /// The changed files that selected tests, when a comparison did.
    pub comparison: Option<Comparison>,
}

/// Takes devkit's `--failed RUN` (or `--failed=RUN`) out of the arguments.
pub(crate) fn take_failed(args: &[String]) -> Result<(Vec<String>, Option<i64>), String> {
    let mut remaining = Vec::new();
    let mut failed = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = match arg.strip_prefix("--failed") {
            _ if arg == "--" => {
                remaining.push(arg.clone());
                remaining.extend(args.cloned());
                break;
            }
            Some("") => args.next().map(String::as_str).unwrap_or_default(),
            Some(value) if value.starts_with('=') => &value[1..],
            _ => {
                remaining.push(arg.clone());
                continue;
            }
        };
        let run = value
            .parse()
            .map_err(|error| format!("--failed needs a run ID, not {value:?}: {error}"))?;
        if failed.replace(run).is_some() {
            return Err("--failed names one run".into());
        }
    }
    Ok((remaining, failed))
}

/// Consumes devkit's `--changed` and `--base REF` (or `--base=REF`, which
/// implies `--changed`) before nextest sees them, then applies `narrowing`.
/// Explicit filtersets intersect the changed selection.
pub(crate) fn nextest_args(
    root: &Path,
    source: &Tree,
    args: &[String],
    narrowing: &Narrowing,
) -> Result<Narrowed, String> {
    let mut narrowed = changed_args(root, source, args, narrowing.base.as_deref())?;
    if !narrowed.unchanged
        && let Some(reports) = &narrowing.rerun
    {
        let failed = crate::junit::failed(reports)?;
        if failed.tests.is_empty() {
            narrowed.unchanged = true;
        } else {
            if !failed.packages.is_empty() && !names_packages(&narrowed.args) {
                let base = Workspace::read(root)?;
                let common = base
                    .members()
                    .map(|(name, _)| name)
                    .filter(|name| failed.packages.contains(*name));
                add_packages(&mut narrowed.args, common);
                if !names_packages(&narrowed.args) {
                    return Err("none of the candidate packages exist at the base".into());
                }
            }
            narrowed.args = only_failed(narrowed.args, &failed.tests)?;
        }
    }
    if let Some(failed) = &narrowing.failed {
        if narrowed.unchanged {
            return Err("--failed selects no tests in this scope".into());
        }
        narrowed.args = only_failed(narrowed.args, failed)?;
    }
    Ok(narrowed)
}

/// Keeps only the named tests, and builds only their packages unless the
/// arguments chose packages themselves.
fn only_failed(
    mut remaining: Vec<String>,
    failed: &BTreeSet<FailedTest>,
) -> Result<Vec<String>, String> {
    let filter = failed
        .iter()
        .map(|(binary, name)| format!("(binary_id(={binary}) & test(={name}))"))
        .collect::<Vec<_>>()
        .join(" | ");
    // Nextest names a library by its package alone. A rerun of only
    // library failures need not build the application and its integration
    // tests at the comparison revision. Keep explicit scopes intact.
    if failed.iter().all(|(binary, _)| !binary.contains("::"))
        && remaining
            .iter()
            .all(|arg| matches!(arg.as_str(), "--locked" | "--tests" | "--all-features"))
        && let Some(target) = remaining.iter_mut().find(|arg| *arg == "--tests")
    {
        *target = "--lib".into();
    }
    remaining = intersect_filter(&remaining, &filter)?;
    if !names_packages(&remaining) {
        let packages: BTreeSet<&str> = failed
            .iter()
            .map(|(binary, _)| binary.split_once("::").map_or(binary.as_str(), |(p, _)| p))
            .collect();
        add_packages(&mut remaining, packages);
    }
    Ok(remaining)
}

fn changed_args(
    root: &Path,
    source: &Tree,
    args: &[String],
    default_base: Option<&str>,
) -> Result<Narrowed, String> {
    let mut enabled = default_base.is_some();
    let mut base = default_base.unwrap_or(DEFAULT_BASE).to_owned();
    let mut remaining = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            remaining.push(arg.clone());
            remaining.extend(args.cloned());
            break;
        }
        if arg == "--changed" {
            enabled = true;
        } else if arg == "--base" {
            base = args.next().ok_or("--base needs a Git reference")?.clone();
            enabled = true;
        } else if let Some(value) = arg.strip_prefix("--base=") {
            base = value.to_owned();
            enabled = true;
        } else {
            remaining.push(arg.clone());
        }
    }
    if !enabled {
        return Ok(Narrowed {
            args: remaining,
            unchanged: false,
            comparison: None,
        });
    }
    let comparison = Comparison::capture(root, &base, source)?;
    let plan = &comparison.plan;
    let unchanged = plan.selection.is_empty();
    if !unchanged {
        if let Some(filter) = &plan.filter {
            remaining = intersect_filter(&remaining, filter)?;
        }
        // A report may narrow which tests run, never the set of packages
        // whose dependency features Cargo unifies for this comparison.
        if !names_packages(&remaining) {
            if let Some(packages) = &plan.build {
                add_packages(&mut remaining, packages.iter().map(String::as_str));
            } else {
                remaining.insert(0, "--workspace".into());
            }
        }
    }
    Ok(Narrowed {
        args: remaining,
        unchanged,
        comparison: Some(comparison),
    })
}

/// Keep Cargo package switches before literal test arguments.
fn add_packages<'a>(args: &mut Vec<String>, packages: impl IntoIterator<Item = &'a str>) {
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let scope = packages
        .into_iter()
        .flat_map(|package| ["-p".to_owned(), package.to_owned()]);
    args.splice(end..end, scope);
}

/// Whether nextest arguments (before `--`) already choose packages.
pub(crate) fn names_packages(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| {
            matches!(arg.as_str(), "-p" | "--package" | "--workspace" | "--all")
                || arg.starts_with("--package=")
                || (arg.starts_with("-p") && arg.len() > 2)
        })
}

fn intersect_filter(args: &[String], changed: &str) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    let mut found = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            if !found {
                result.extend(["-E".into(), changed.into()]);
            }
            result.push(arg.clone());
            result.extend(args.cloned());
            return Ok(result);
        }
        if arg == "-E" || arg == "--filterset" || arg == "--filter-expr" {
            let value = args.next().ok_or("missing nextest filterset")?;
            result.extend([arg.clone(), format!("({value}) & ({changed})")]);
            found = true;
        } else if let Some(value) = arg
            .strip_prefix("--filterset=")
            .or_else(|| arg.strip_prefix("--filter-expr="))
            .or_else(|| {
                arg.strip_prefix("-E")
                    .filter(|v| !v.is_empty())
                    .map(|value| value.strip_prefix('=').unwrap_or(value))
            })
        {
            result.extend(["-E".into(), format!("({value}) & ({changed})")]);
            found = true;
        } else {
            result.push(arg.clone());
        }
    }
    if !found {
        result.extend(["-E".into(), changed.into()]);
    }
    Ok(result)
}

/// The tree and commit of the default branch's commits from where `head`
/// left it, nearest first.
#[cfg(feature = "history")]
pub(crate) fn base_commits(root: &Path, head: &str) -> Result<Vec<(String, String)>, String> {
    const COMMITS: &str = "--max-count=60";
    let base = git(root, &["merge-base", head, DEFAULT_BASE])?;
    let log = git(
        root,
        &[
            "log",
            "--first-parent",
            COMMITS,
            "--format=%T %H",
            base.trim(),
        ],
    )?;
    Ok(log
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(tree, commit)| (tree.to_owned(), commit.to_owned()))
        .collect())
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("git path is not UTF-8: {e}"))
}

#[cfg(test)]
mod tests;
