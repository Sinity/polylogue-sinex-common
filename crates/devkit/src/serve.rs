//! Development stacks: watch a checkout's sources and serve its latest build
//! that works.
mod watch;
pub use watch::SourceWatch;

use std::{
    fs,
    path::{Path, PathBuf},
};

/// A running stack `S` and the programs it runs, kept apart from Cargo's
/// output: a later build overwrites that, and going back needs the old one.
///
/// Two builds of a daemon cannot hold one socket or store at a time, so a
/// replacement stops the running stack first. Dropping `S` must stop it, as
/// dropping a [`Process`](crate::process::Process) does. The caller holds the
/// checkout's [`development_lock`](crate::process::development_lock).
pub struct Stack<S> {
    kept: PathBuf,
    generation: u64,
    programs: PathBuf,
    running: Option<S>,
}

/// What serves after [`Stack::replace`].
#[derive(Debug, PartialEq, Eq)]
pub enum Replaced {
    New,
    /// The new build did not start, for this reason; the previous one runs.
    Previous(String),
    /// Neither started. The stack is down until a later build replaces it.
    Neither {
        new: String,
        previous: String,
    },
}

impl<S> Stack<S> {
    /// Copies `programs` and calls `start` with the directory holding the
    /// copies, under their file names.
    pub fn start(
        checkout: &Path,
        programs: &[PathBuf],
        start: impl FnOnce(&Path) -> Result<S, String>,
    ) -> Result<Self, String> {
        let kept = checkout.join("target/devkit-serving");
        // Left by a runner that was killed; the lock says none is running.
        remove(&kept)?;
        let copies = copy(&kept.join("0"), programs)?;
        Ok(Self {
            running: Some(start(&copies)?),
            kept,
            generation: 0,
            programs: copies,
        })
    }

    /// The running stack, unless it was stopped or neither build of the last
    /// replacement started.
    pub fn running(&mut self) -> Option<&mut S> {
        self.running.as_mut()
    }

    /// Stops the stack, as after one of its processes ended by itself. The
    /// programs stay for [`Stack::replace`] to go back to.
    pub fn stop(&mut self) {
        self.running = None;
    }

    /// Stops the stack and starts `programs` in its place, or the previous
    /// ones again when those do not start. An error leaves the stack running.
    pub fn replace(
        &mut self,
        programs: &[PathBuf],
        mut start: impl FnMut(&Path) -> Result<S, String>,
    ) -> Result<Replaced, String> {
        let next = self.kept.join((self.generation + 1).to_string());
        remove(&next)?;
        let next = copy(&next, programs)?;
        self.generation += 1;
        self.running = None;
        let new = match start(&next) {
            Ok(running) => {
                self.running = Some(running);
                let previous = std::mem::replace(&mut self.programs, next);
                discard(&previous);
                return Ok(Replaced::New);
            }
            Err(error) => error,
        };
        discard(&next);
        match start(&self.programs) {
            Ok(running) => {
                self.running = Some(running);
                Ok(Replaced::Previous(new))
            }
            Err(previous) => Ok(Replaced::Neither { new, previous }),
        }
    }
}

impl<S> Drop for Stack<S> {
    fn drop(&mut self) {
        self.running = None;
        discard(&self.kept);
    }
}

fn copy(directory: &Path, programs: &[PathBuf]) -> Result<PathBuf, String> {
    fs::create_dir_all(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    for program in programs {
        let name = program
            .file_name()
            .ok_or_else(|| format!("{} names no program", program.display()))?;
        fs::copy(program, directory.join(name))
            .map_err(|e| format!("keeping {}: {e}", program.display()))?;
    }
    Ok(directory.to_owned())
}

fn remove(directory: &Path) -> Result<(), String> {
    match fs::remove_dir_all(directory) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", directory.display()))
        }
        _ => Ok(()),
    }
}

/// Copies no longer served only take space; the next start removes them.
fn discard(directory: &Path) {
    if let Err(error) = remove(directory) {
        eprintln!("devkit: {error}");
    }
}

#[cfg(test)]
mod tests;
