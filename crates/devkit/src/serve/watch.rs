//! Watch checkout inputs from before the first build. Re-read them only after
//! a change notice, so an editor's no-op save cannot cause a rebuild.

use notify::event::{AccessKind, AccessMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, sync_channel};
use std::time::Duration;

#[derive(Clone)]
struct Sources {
    checkout: PathBuf,
    /// Relative to the checkout.
    inputs: Vec<PathBuf>,
    /// Single files anywhere, by absolute path.
    files: Vec<PathBuf>,
    excluded: Vec<PathBuf>,
}

impl Sources {
    fn includes(&self, path: &Path) -> bool {
        self.files.iter().any(|file| file == path) || self.holds_input(path)
    }

    fn holds_input(&self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(&self.checkout) else {
            return false;
        };
        !self.excluded.iter().any(|root| path.starts_with(root))
            && !relative.components().any(|component| {
                matches!(
                    component.as_os_str().to_str(),
                    Some("target" | ".git" | ".direnv" | "fuzz" | "node_modules")
                )
            })
            && self
                .inputs
                .iter()
                .any(|input| relative.starts_with(input) || input.starts_with(relative))
    }
}

/// Watches the inputs of a checkout's build.
pub struct SourceWatch {
    source: Sources,
    watcher: RecommendedWatcher,
    changes: Receiver<()>,
    /// Directory identities let us renew watches on renamed or replaced trees.
    watched: BTreeMap<PathBuf, (u64, u64)>,
}

impl SourceWatch {
    /// Watches `inputs`, files and directories relative to `checkout`, whether
    /// or not they exist yet, and the single file of each absolute path. Build
    /// outputs are left out, as is `scratch`, a directory the stack writes.
    pub fn new(
        checkout: &Path,
        inputs: &[impl AsRef<Path>],
        scratch: &Path,
    ) -> Result<Self, String> {
        // Exclusions are compared as resolved paths, so the checkout is
        // resolved too: a temporary directory can be reached through a link
        // such as `/proc/PID/fd/N`.
        let checkout = &fs::canonicalize(checkout).map_err(|e| e.to_string())?;
        let mut excluded = vec![fs::canonicalize(scratch).map_err(|e| e.to_string())?];
        for name in [
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_TARGET_DIR",
            "CARGO_BUILD_BUILD_DIR",
        ] {
            if let Some(path) = std::env::var_os(name).filter(|value| !value.is_empty()) {
                let path = checkout.join(path);
                excluded.push(fs::canonicalize(&path).unwrap_or(path));
            }
        }
        excluded.retain(|path| path != checkout);
        let (files, inputs): (Vec<&Path>, Vec<&Path>) = inputs
            .iter()
            .map(AsRef::as_ref)
            .partition(|input| input.is_absolute());
        let source = Sources {
            checkout: checkout.to_owned(),
            inputs: inputs.into_iter().map(Path::to_owned).collect(),
            files: files
                .into_iter()
                .map(|file| {
                    let (Some(directory), Some(name)) = (file.parent(), file.file_name()) else {
                        return Err(format!("{} is no file", file.display()));
                    };
                    // The file may be a link; its directory's notices name it.
                    fs::canonicalize(directory)
                        .map(|directory| directory.join(name))
                        .map_err(|e| format!("{}: {e}", directory.display()))
                })
                .collect::<Result<_, _>>()?,
            excluded,
        };
        let (changed, changes) = sync_channel(1);
        let scope = source.clone();
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let needed = match result {
                Err(error) => {
                    eprintln!("watching development sources: {error}");
                    true
                }
                Ok(event) => {
                    event.need_rescan()
                        || (!matches!(
                            event.kind,
                            EventKind::Access(
                                AccessKind::Open(_)
                                    | AccessKind::Read
                                    | AccessKind::Close(AccessMode::Read)
                            )
                        ) && event.paths.iter().any(|path| scope.includes(path)))
                }
            };
            if needed {
                // A full slot already requests a rescan. A dropped receiver
                // means the development loop has stopped watching.
                changed.try_send(()).ok();
            }
        })
        .map_err(|e| format!("watching development sources: {e}"))?;
        Ok(Self {
            source,
            watcher,
            changes,
            watched: BTreeMap::new(),
        })
    }

    /// Whether a change was noticed, waiting up to `wait` for one.
    pub fn changed(&self, wait: Duration) -> Result<bool, String> {
        match self.changes.recv_timeout(wait) {
            Ok(()) => Ok(true),
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => Err("development source watcher stopped".into()),
        }
    }

    /// Forgets a notice that arrived since; the next fingerprint covers it.
    pub fn take_pending(&self) {
        // Drain at most one coalesced notice. changed() reports a stopped watcher.
        if let Err(TryRecvError::Disconnected) = self.changes.try_recv() {
            eprintln!("development source watcher stopped");
        }
    }

    /// A hash of the inputs' names and contents. Also watches directories
    /// that are new, so call it before the first build and after each change.
    pub fn fingerprint(&mut self) -> Result<blake3::Hash, String> {
        let mut directories = BTreeSet::new();
        let mut files = BTreeSet::new();
        self.collect(self.source.checkout.clone(), &mut directories, &mut files)?;
        for file in self.source.files.clone() {
            // An editor replaces a file by renaming another over it, which
            // only its directory sees.
            let directory = file.parent().expect("a file's directory").to_owned();
            if !directories.contains(&directory) && self.watch(&directory)? {
                directories.insert(directory);
            }
            files.insert(file);
        }
        self.watched.retain(|path, _| {
            if directories.contains(path) {
                true
            } else {
                if let Err(e) = self.watcher.unwatch(path) {
                    eprintln!("removing watch on {}: {e}", path.display());
                }
                false
            }
        });

        let mut hash = blake3::Hasher::new();
        for file in files {
            let Some(contents) = present(fs::read(&file), &file)? else {
                continue;
            };
            let name = file.strip_prefix(&self.source.checkout).unwrap_or(&file);
            hash.update(&(name.as_os_str().len() as u64).to_le_bytes());
            hash.update(name.as_os_str().as_encoded_bytes());
            hash.update(&(contents.len() as u64).to_le_bytes());
            hash.update(&contents);
        }
        Ok(hash.finalize())
    }

    /// Watches a directory, anew when another took its place. False when it
    /// is gone.
    fn watch(&mut self, directory: &Path) -> Result<bool, String> {
        let Some(meta) = present(fs::metadata(directory), directory)? else {
            return Ok(false);
        };
        let identity = (meta.dev(), meta.ino());
        if self.watched.get(directory) == Some(&identity) {
            return Ok(true);
        }
        if self.watched.remove(directory).is_some()
            && let Err(e) = self.watcher.unwatch(directory)
        {
            eprintln!(
                "removing watch on replaced directory {}: {e}",
                directory.display()
            );
        }
        match self.watcher.watch(directory, RecursiveMode::NonRecursive) {
            Ok(()) => {
                self.watched.insert(directory.to_owned(), identity);
                Ok(true)
            }
            Err(e) if matches!(e.kind, notify::ErrorKind::PathNotFound) => Ok(false),
            Err(e) => Err(format!("watching {}: {e}", directory.display())),
        }
    }

    fn collect(
        &mut self,
        path: PathBuf,
        directories: &mut BTreeSet<PathBuf>,
        files: &mut BTreeSet<PathBuf>,
    ) -> Result<(), String> {
        if !self.source.holds_input(&path) {
            return Ok(());
        }
        let Some(meta) = present(fs::symlink_metadata(&path), &path)? else {
            return Ok(());
        };
        if meta.is_file() {
            files.insert(path);
        } else if meta.is_dir() {
            // Watch the parent before enumerating its children. A child
            // added while we register these watches sends another notice.
            if !self.watch(&path)? {
                return Ok(());
            }
            if let Some(entries) = present(fs::read_dir(&path), &path)? {
                for entry in entries {
                    if let Some(entry) = present(entry, &path)? {
                        self.collect(entry.path(), directories, files)?;
                    }
                }
            }
            directories.insert(path);
        }
        Ok(())
    }
}

fn present<T>(result: std::io::Result<T>, path: &Path) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        // Editors can rename a file or directory between listing and reading it.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests;
