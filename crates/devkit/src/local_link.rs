//! Building a Cargo workspace against a local checkout of a Git dependency.
//!
//! A link is a Cargo configuration file, [`COMMON_PATCH_FILE`], that patches
//! the dependency's crates to the checkout and names a lock file of its own.
//! No tracked file changes: `Cargo.lock` keeps the pinned commit, and builds
//! use it again once the link is removed.
//!
//! The checkout is read as it is at each build, and everything built in the
//! workspace uses the link. Link in a worktree nobody else builds in.
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

/// The Cargo patch file present while the shared crates are linked,
/// relative to the workspace root.
pub const COMMON_PATCH_FILE: &str = ".cargo/local.toml";

/// Whether the workspace builds against a local checkout of the shared
/// crates, whose content its own Git tree does not record.
pub fn linked(root: &Path) -> bool {
    root.join(COMMON_PATCH_FILE).exists()
}

type Result<T> = std::result::Result<T, String>;

/// Holds the resolved lock of the active link, relative to the workspace
/// root. Git ignores it, and it is gone while nothing is linked.
const LINKS: &str = ".cargo/common-link";

/// A Cargo workspace and the Git dependency a local checkout replaces in it.
pub struct LocalLink<'a> {
    /// The directory of the workspace's `Cargo.toml`, `Cargo.lock` and
    /// `.cargo/config.toml`, which includes [`COMMON_PATCH_FILE`] optionally.
    pub root: &'a Path,
    pub repository: &'a str,
}

impl LocalLink<'_> {
    /// Resolves the workspace against `checkout` and makes that the link in
    /// force, returning the linked crates. The new link takes effect in one
    /// rename after it resolved: until then, and after an error or a killed
    /// process, builds use what they used before.
    pub fn link(&self, checkout: &Path) -> Result<Vec<String>> {
        let checkout = fs::canonicalize(checkout)
            .map_err(|error| format!("{}: {error}", checkout.display()))?;
        let available = crate_directories(&crate::cargo_metadata(&checkout, &["--no-deps"])?);
        let root = fs::canonicalize(self.root)
            .map_err(|error| format!("{}: {error}", self.root.display()))?;
        let _held = hold(&root)?;
        let active = active(&root)?.map(|link| link.directory);
        keep_only(&root, active.as_deref())?;
        let resolved = self.resolve(&root, &available);
        let kept = match &resolved {
            Ok((_, directory)) => Some(directory.as_path()),
            Err(_) => active.as_deref(),
        };
        // What is no longer in force is unused, so failing to remove it
        // leaves only a directory that the next link or unlink removes.
        let removed = keep_only(&root, kept);
        let (names, _) = resolved?;
        removed?;
        Ok(names)
    }

    /// Resolves a candidate beside the link in force, then replaces it.
    fn resolve(
        &self,
        root: &Path,
        available: &BTreeMap<String, PathBuf>,
    ) -> Result<(Vec<String>, PathBuf)> {
        let links = root.join(LINKS);
        let directory = (0_u64..)
            .map(|number| links.join(number.to_string()))
            .find(|directory| !directory.exists())
            .expect("a free number");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("creating {}: {error}", directory.display()))?;
        write(&links.join(".gitignore"), b"*\n")?;
        let pinned = root.join("Cargo.lock");
        let pinned =
            fs::read(&pinned).map_err(|error| format!("reading {}: {error}", pinned.display()))?;
        let candidate = Candidate {
            root,
            config: directory.join("local.toml"),
            lock: directory.join("Cargo.lock"),
        };
        // A new package may exist only in this checkout. Seed the patches of
        // every crate before asking Cargo to resolve the workspace's graph,
        // then keep only those it uses.
        let every = available.keys().cloned().collect();
        let graph = candidate.resolve(
            &patch_config(self.repository, &every, available, &candidate.lock)?,
            &pinned,
        )?;
        let used = shared_crates(&graph, self.repository);
        if used.is_empty() {
            return Err(format!(
                "no workspace dependency comes from {}",
                self.repository
            ));
        }
        let graph = candidate.resolve(
            &patch_config(self.repository, &used, available, &candidate.lock)?,
            &pinned,
        )?;
        if let Some(package) = graph["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|package| from_repository(&package["source"], self.repository))
        {
            return Err(format!(
                "crate {} still resolves to Git; the checkout does not satisfy this workspace",
                package["name"].as_str().unwrap_or("unknown")
            ));
        }
        let patch = root.join(COMMON_PATCH_FILE);
        fs::rename(&candidate.config, &patch)
            .map_err(|error| format!("writing {}: {error}", patch.display()))?;
        Ok((used.into_iter().collect(), directory))
    }

    /// Returns builds to the commit `Cargo.lock` pins. Whether anything was
    /// linked.
    pub fn unlink(&self) -> Result<bool> {
        let root = self.root;
        let _held = hold(root)?;
        let linked = linked(root);
        remove(fs::remove_file, &root.join(COMMON_PATCH_FILE))?;
        remove(fs::remove_dir_all, &root.join(LINKS))?;
        Ok(linked)
    }
}

/// A link being resolved, which no other Cargo command sees.
struct Candidate<'a> {
    root: &'a Path,
    config: PathBuf,
    lock: PathBuf,
}

impl Candidate<'_> {
    /// Cargo's graph of the workspace under `config`, from the `pinned` lock.
    /// The settings given on the command line win over a link in force.
    fn resolve(&self, config: &str, pinned: &[u8]) -> Result<Value> {
        write(&self.config, config.as_bytes())?;
        write(&self.lock, pinned)?;
        crate::cargo_metadata(self.root, &["--config".as_ref(), self.config.as_os_str()])
    }
}

/// Keeps other link commands of this workspace waiting until dropped.
fn hold(root: &Path) -> Result<fs::File> {
    let directory = root.join(".cargo");
    fs::File::open(&directory)
        .and_then(|held| held.lock().map(|()| held))
        .map_err(|error| format!("locking {}: {error}", directory.display()))
}

/// A link in force.
pub(crate) struct Link {
    pub repository: String,
    /// The directory each linked crate is built from.
    pub crates: BTreeMap<String, PathBuf>,
    /// Holds its lock file.
    directory: PathBuf,
}

/// The link in force at `root`, as [`patch_config`] wrote it.
pub(crate) fn active(root: &Path) -> Result<Option<Link>> {
    let patch = root.join(COMMON_PATCH_FILE);
    let config = match fs::read_to_string(&patch) {
        Ok(config) => config,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("reading {}: {error}", patch.display())),
    };
    let value = |start: &str, end: &str| {
        config.lines().find_map(|line| {
            let quoted = line.strip_prefix(start)?.strip_suffix(end)?;
            serde_json::from_str::<String>(quoted).ok()
        })
    };
    let crates = config
        .lines()
        .filter_map(|line| {
            let (name, path) = line.split_once(" = { path = ")?;
            let path: PathBuf = serde_json::from_str(path.strip_suffix(" }")?).ok()?;
            Some((name.to_owned(), path))
        })
        .collect();
    let read = value("[patch.", "]").zip(value(LOCK_SETTING, ""));
    let (repository, lock) = read.ok_or_else(|| {
        format!(
            "{} is not a link this version made; run unlink-common",
            patch.display()
        )
    })?;
    Ok(Some(Link {
        repository,
        crates,
        directory: Path::new(&lock).parent().unwrap_or(root).to_owned(),
    }))
}

/// Removes every resolved link but `kept`.
fn keep_only(root: &Path, kept: Option<&Path>) -> Result<()> {
    let links = root.join(LINKS);
    if kept.is_none() {
        return remove(fs::remove_dir_all, &links);
    }
    let failed = |error: io::Error| format!("reading {}: {error}", links.display());
    let entries = match fs::read_dir(&links) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(error)),
    };
    for entry in entries {
        let entry = entry.map_err(failed)?;
        if entry.file_type().map_err(failed)?.is_dir() && Some(entry.path().as_path()) != kept {
            remove(fs::remove_dir_all, &entry.path())?;
        }
    }
    Ok(())
}

fn from_repository(source: &Value, repository: &str) -> bool {
    source
        .as_str()
        .and_then(|source| source.strip_prefix("git+"))
        .and_then(|source| source.split(['?', '#']).next())
        == Some(repository)
}

fn shared_crates(metadata: &Value, repository: &str) -> BTreeSet<String> {
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|package| package["dependencies"].as_array().into_iter().flatten())
        .filter(|dependency| from_repository(&dependency["source"], repository))
        .filter_map(|dependency| dependency["name"].as_str().map(str::to_owned))
        .collect()
}

fn crate_directories(metadata: &Value) -> BTreeMap<String, PathBuf> {
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|package| {
            let name = package["name"].as_str()?;
            let manifest = Path::new(package["manifest_path"].as_str()?);
            Some((name.to_owned(), manifest.parent()?.to_owned()))
        })
        .collect()
}

const LOCK_SETTING: &str = "lockfile-path = ";

fn patch_config(
    repository: &str,
    used: &BTreeSet<String>,
    available: &BTreeMap<String, PathBuf>,
    lock: &Path,
) -> Result<String> {
    let mut config = format!(
        "# Local dependency checkout; removed by unlinking.\n[resolver]\n{LOCK_SETTING}{}\n\n[patch.{}]\n",
        toml_string(&lock.display().to_string()),
        toml_string(repository)
    );
    for name in used {
        let directory = available
            .get(name)
            .ok_or_else(|| format!("the checkout has no crate {name}"))?;
        config += &format!(
            "{name} = {{ path = {} }}\n",
            toml_string(&directory.display().to_string())
        );
    }
    Ok(config)
}

fn toml_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string is JSON serializable")
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).map_err(|error| format!("writing {}: {error}", path.display()))
}

/// Removes `path` with `how`; one that is not there is already removed.
fn remove(how: impl Fn(PathBuf) -> io::Result<()>, path: &Path) -> Result<()> {
    match how(path.to_owned()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("removing {}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
