//! Owned service process groups and source changes for development commands.
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Child, Command, ExitStatus},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

type Groups = Arc<Mutex<BTreeMap<u32, Arc<AtomicI32>>>>;

/// The first interrupt or termination signal this process received, or 0.
#[cfg(feature = "history")]
static ENDING: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "history")]
type Ending = Box<dyn Fn(i32) + Send>;
#[cfg(feature = "history")]
static ON_ENDING: Mutex<BTreeMap<i64, Ending>> = Mutex::new(BTreeMap::new());

/// The signal that is ending this process, once one arrived.
#[cfg(feature = "history")]
pub(crate) fn ending_signal() -> Option<i32> {
    Some(ENDING.load(Ordering::Acquire)).filter(|signal| *signal != 0)
}

/// Calls `record` when a signal ends this process, after its children were
/// told and before the process itself dies. SIGKILL cannot be observed.
#[cfg(feature = "history")]
pub(crate) fn on_ending(id: i64, record: Ending) -> Result<(), String> {
    groups()?;
    ON_ENDING
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id, record);
    Ok(())
}

#[cfg(feature = "history")]
pub(crate) fn forget_ending(id: i64) {
    if let Ok(mut recorders) = ON_ENDING.lock() {
        recorders.remove(&id);
    }
}

#[cfg(feature = "history")]
fn record_ending(signal: i32) {
    let first = ENDING
        .compare_exchange(0, signal, Ordering::AcqRel, Ordering::Acquire)
        .is_ok();
    if first && let Ok(recorders) = ON_ENDING.lock() {
        for record in recorders.values() {
            record(signal);
        }
    }
}

fn groups() -> Result<&'static Groups, String> {
    static GROUPS: OnceLock<Result<Groups, String>> = OnceLock::new();
    GROUPS
        .get_or_init(|| {
            let mut signals = Signals::new([SIGINT, SIGTERM]).map_err(|e| e.to_string())?;
            let groups: Groups = Arc::default();
            let watched = Arc::clone(&groups);
            std::thread::Builder::new()
                .name("devkit service signals".into())
                .spawn(move || {
                    for signal in signals.forever() {
                        let idle = {
                            let groups = watched.lock().unwrap();
                            for (&pid, received) in groups.iter() {
                                received.store(signal, Ordering::Release);
                                if let Err(error) = signal_group(pid, signal) {
                                    eprintln!("devkit: could not forward signal {signal} to group {pid}: {error}");
                                }
                            }
                            groups.is_empty()
                        };
                        #[cfg(feature = "history")]
                        record_ending(signal);
                        if idle
                            && let Err(error) = signal_hook::low_level::emulate_default_handler(signal)
                        {
                            eprintln!("devkit: could not restore signal {signal}: {error}");
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(groups)
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn signal_group(pid: u32, signal: i32) -> io::Result<bool> {
    // The group's leader stays unreaped until its final signal, so its id
    // cannot be assigned to another process group.
    if unsafe { libc::killpg(pid as libc::pid_t, signal) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Destructors must reap their child even during an assertion failure.
pub(crate) fn kill_and_wait(child: &mut Child) {
    if let Err(error) = child.kill() {
        eprintln!("devkit: failed to kill child {}: {error}", child.id());
    }
    if let Err(error) = child.wait() {
        eprintln!("devkit: failed to reap child {}: {error}", child.id());
    }
}

pub struct Process {
    child: Child,
    received: Arc<AtomicI32>,
    finished: Option<Result<ExitStatus, String>>,
}
impl Process {
    /// Starts a development-stack service in its own group. Ordinary run steps
    /// use the caller's group so terminal signals reach them directly.
    pub fn start(command: &mut Command) -> Result<Self, String> {
        let mut groups = groups()?.lock().map_err(|e| e.to_string())?;
        let child = command
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{command:?}: {e}"))?;
        let received = Arc::new(AtomicI32::new(0));
        groups.insert(child.id(), Arc::clone(&received));
        Ok(Self {
            child,
            received,
            finished: None,
        })
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    fn exit_status(&self, flags: i32) -> Result<Option<ExitStatus>, String> {
        // WNOWAIT observes exit without releasing the leader's pid.
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        let flags = libc::WEXITED | libc::WNOWAIT | flags;
        loop {
            let result = unsafe { libc::waitid(libc::P_PID, self.id(), info.as_mut_ptr(), flags) };
            if result == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(format!("waiting for child: {error}"));
            }
        }
        let info = unsafe { info.assume_init() };
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        let code = unsafe { info.si_status() };
        let raw = if info.si_code == libc::CLD_EXITED {
            code << 8
        } else {
            code | if info.si_code == libc::CLD_DUMPED {
                0x80
            } else {
                0
            }
        };
        Ok(Some(ExitStatus::from_raw(raw)))
    }
    #[cfg(feature = "runner")]
    pub(crate) fn stdout(&mut self) -> std::process::ChildStdout {
        self.child.stdout.take().expect("piped stdout")
    }

    /// The child's standard error, when it was piped.
    #[cfg(feature = "runner")]
    pub(crate) fn stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.child.stderr.take()
    }

    #[cfg(feature = "runner")]
    pub(crate) fn kill_group(&self) -> Result<(), String> {
        signal_group(self.id(), libc::SIGKILL)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Keep the leader reserved until the build timer has stopped.
    #[cfg(feature = "runner")]
    pub(crate) fn await_exit(&self) -> Result<(), String> {
        self.exit_status(0).map(|_| ())
    }

    pub fn poll(&mut self) -> Result<Option<ExitStatus>, String> {
        if let Some(finished) = &self.finished {
            return finished.clone().map(Some);
        }
        if self.received.load(Ordering::Acquire) != 0 {
            self.stop()?;
            return self
                .finished
                .as_ref()
                .expect("finished process")
                .clone()
                .map(Some);
        }
        self.exit_status(libc::WNOHANG)
    }
    pub fn wait(&mut self) -> Result<ExitStatus, String> {
        if let Some(finished) = &self.finished {
            return finished.clone();
        }
        // poll observes forwarded signals as well as an ordinary child exit.
        loop {
            if let Some(status) = self.poll()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn stop(&mut self) -> Result<(), String> {
        if let Some(finished) = &self.finished {
            return finished.clone().map(|_| ());
        }
        // A received signal has already reached the group through the
        // signal thread. A service takes a repeated signal as an order to
        // stop without draining, so it is sent once.
        if self.received.load(Ordering::Acquire) == 0 {
            signal_group(self.id(), SIGTERM).map_err(|e| e.to_string())?;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        // Give descendants their grace period even if the leader exits first.
        // The leader stays unreaped until the group's final signal.
        while Instant::now() < deadline && signal_group(self.id(), 0).map_err(|e| e.to_string())? {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut groups = groups()?.lock().map_err(|e| e.to_string())?;
        signal_group(self.id(), libc::SIGKILL).map_err(|e| e.to_string())?;
        self.reap(&mut groups).map(|_| ())
    }

    #[cfg(feature = "runner")]
    pub(crate) fn finish_command(&mut self) -> Result<ExitStatus, String> {
        let mut groups = groups()?.lock().map_err(|e| e.to_string())?;
        self.reap(&mut groups)
    }

    fn reap(&mut self, groups: &mut BTreeMap<u32, Arc<AtomicI32>>) -> Result<ExitStatus, String> {
        groups.remove(&self.id());
        let finished = self.child.wait().map_err(|e| e.to_string());
        self.finished = Some(finished.clone());
        finished
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if self.finished.is_none()
            && let Err(error) = self.stop()
        {
            eprintln!(
                "devkit: failed to stop process group {}: {error}",
                self.id()
            );
        }
    }
}

/// Keep the file in place so every process locks the same inode.
pub fn development_lock(root: &Path) -> Result<fs::File, String> {
    let directory = root.join("target");
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let path = directory.join("devkit-development.lock");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("development lock {}: {e}", path.display()))?;
    file.try_lock()
        .map_err(|e| format!("development stack already running or lock unavailable: {e}"))?;
    Ok(file)
}

/// Hash source contents, including additions and removals, without build outputs
/// or files under `excluded`.
pub fn source_hash_excluding(
    root: &Path,
    excluded: &[std::path::PathBuf],
) -> Result<blake3::Hash, String> {
    crate::files::hash(&[root.to_owned()], &[], false, |path, directory| {
        if excluded.iter().any(|excluded| path.starts_with(excluded)) {
            return false;
        }
        if directory {
            path == root
                || !matches!(
                    path.file_name().and_then(|s| s.to_str()),
                    Some("target" | ".git" | ".direnv" | "fuzz")
                )
        } else {
            path.extension()
                .is_some_and(|e| e == "rs" || e == "toml" || e == "json")
                || path.file_name().is_some_and(|name| name == "Cargo.lock")
        }
    })
}

mod held;
pub use held::{Held, is_held_worker, stop_here};

#[cfg(test)]
mod tests;
