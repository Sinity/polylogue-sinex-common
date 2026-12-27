//! What a linked checkout of the shared crates changes for this workspace:
//! the crates that differ from the commit `Cargo.lock` pins, and the members
//! that use them.
use super::{FileRules, Package, Rule, Selection, Workspace, changed_since, git, select_files};
use crate::{
    Tree,
    local_link::{self, COMMON_PATCH_FILE},
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// The linked checkout as one selection saw it.
pub(super) struct Linked {
    checkout: PathBuf,
    source: Tree,
    /// The shared crates a package outside the checkout depends on.
    used: BTreeSet<String>,
    /// The shared crates whose code changed, with every shared crate that
    /// depends on one, or None when the change could reach any of them.
    crates: Option<BTreeSet<String>>,
}

impl Linked {
    pub(super) fn capture(root: &Path) -> Result<Option<Self>, String> {
        let Some(link) = local_link::active(root)? else {
            return Ok(None);
        };
        let directory = link
            .crates
            .values()
            .next()
            .ok_or("the link names no crate")?;
        let checkout = PathBuf::from(git(directory, &["rev-parse", "--show-toplevel"])?.trim_end());
        let source = Tree::observe(&checkout);
        let lock = root.join("Cargo.lock");
        let lock =
            fs::read_to_string(&lock).map_err(|error| format!("{}: {error}", lock.display()))?;
        let crates = match pinned_commit(&lock, &link.repository) {
            // A checkout can lack the pinned commit.
            Some(commit)
                if git(
                    &checkout,
                    &["cat-file", "-e", &format!("{commit}^{{commit}}")],
                )
                .is_ok() =>
            {
                changed_crates(&checkout, commit)?
            }
            _ => None,
        };
        Ok(Some(Self {
            checkout,
            source,
            used: link.crates.into_keys().collect(),
            crates,
        }))
    }

    pub(super) fn verify_source(&self) -> Result<(), String> {
        if Tree::observe(&self.checkout) != self.source {
            return Err("linked checkout changed while selecting affected checks".into());
        }
        Ok(())
    }

    /// The members that use a changed shared crate, or None when the change
    /// could reach any member.
    pub(super) fn consumers(&self, packages: &[Package]) -> Option<FileRules> {
        let changed = self.crates.as_ref()?;
        let mut unnamed: BTreeSet<&String> = self.used.intersection(changed).collect();
        let mut rules = Vec::new();
        for package in packages {
            let used: BTreeSet<String> = package
                .git_dependencies
                .intersection(changed)
                .cloned()
                .collect();
            unnamed.retain(|name| !used.contains(*name));
            if !used.is_empty() {
                rules.push(Rule::SharedCrates(package.name.clone(), used));
            }
        }
        // One that no member names is used by a package outside the
        // workspace, and any member may depend on that.
        if !unnamed.is_empty() {
            return None;
        }
        if rules.is_empty() {
            rules.push(Rule::NoConsumer);
        }
        Some(FileRules::new(COMMON_PATCH_FILE, rules))
    }
}

/// The one commit of `repository` a lock file pins.
fn pinned_commit<'a>(lock: &'a str, repository: &str) -> Option<&'a str> {
    let commits: BTreeSet<&str> = lock
        .lines()
        .filter_map(|line| {
            line.strip_prefix("source = \"git+")?
                .strip_prefix(repository)?
                .strip_suffix('"')?
                .rsplit_once('#')
        })
        .filter(|(reference, _)| reference.is_empty() || reference.starts_with('?'))
        .map(|(_, commit)| commit)
        .collect();
    let mut commits = commits.into_iter();
    commits.next().filter(|_| commits.next().is_none())
}

/// The checkout is compared with the pinned commit itself, not where it left
/// it: a checkout behind the pin takes code away.
fn changed_crates(checkout: &Path, pinned: &str) -> Result<Option<BTreeSet<String>>, String> {
    let shared = Workspace::read(checkout)?;
    let files = changed_since(&shared.root, pinned)?;
    let (selection, _) = select_files(&shared.root, &files, &shared.packages, pinned)?;
    Ok(match selection {
        Selection::Workspace => None,
        Selection::Tests(tests) => Some(shared.with_dependents(tests.with_dependents.iter())),
    })
}

#[cfg(test)]
mod tests;
