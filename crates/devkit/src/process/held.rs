//! A child process held at a fault point, for crash tests.
//!
//! The test re-executes its own binary to run one other test, the worker,
//! which does real work and calls [`stop_here`] at the point to crash at.
//! [`Held::start`] returns once the worker has stopped there; the test then
//! kills it, so it dies exactly at that point, and checks what survived.
//!
//! ```rust,ignore
//! #[test]
//! fn worker() {
//!     if !devkit::process::is_held_worker() { return; }
//!     write_half_of_something();
//!     devkit::process::stop_here();
//! }
//!
//! #[test]
//! fn a_crash_midway_leaves_a_readable_store() {
//!     let held = devkit::process::Held::start("tests::worker", |worker| {
//!         worker.env("STORE", dir.path());
//!     });
//!     held.kill();
//!     // reopen and check
//! }
//! ```

use std::{
    os::unix::process::ExitStatusExt,
    process::{Child, Command, ExitStatus, Stdio},
};

/// Set in the worker's environment to the test name it runs.
const WORKER_ENV: &str = "DEVKIT_HELD_WORKER";

/// Whether this process is a worker [`Held::start`] started. A worker test
/// returns at once otherwise, so an ordinary run passes it.
pub fn is_held_worker() -> bool {
    std::env::var_os(WORKER_ENV).is_some()
}

/// Stops this process with `SIGSTOP` at the fault point. A held worker is
/// killed while stopped and never continues.
pub fn stop_here() -> ! {
    // SAFETY: raising a signal on the current process has no preconditions.
    unsafe { libc::raise(libc::SIGSTOP) };
    unreachable!("the test kills a held worker while it is stopped")
}

/// A worker stopped at its fault point. Dropping it kills it.
pub struct Held {
    child: Option<Child>,
}

impl Held {
    /// Runs the test named `test` (its full path, as `--exact` takes it)
    /// from this test binary, with `configure` applied to the command, and
    /// returns once it has stopped at [`stop_here`]. Panics if the worker
    /// exits or dies before reaching it.
    pub fn start(test: &str, configure: impl FnOnce(&mut Command)) -> Held {
        let mut command = Command::new(std::env::current_exe().expect("the test binary's path"));
        command
            .args(["--exact", test, "--nocapture"])
            .env(WORKER_ENV, test)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        configure(&mut command);
        let child = command.spawn().expect("the worker starts");
        let pid = child.id() as libc::pid_t;
        let held = Held { child: Some(child) };
        let mut status = 0;
        loop {
            // SAFETY: waits on this process's own unreaped child.
            let waited = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) };
            if waited == pid {
                break;
            }
            let error = std::io::Error::last_os_error();
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::Interrupted,
                "waiting for worker {test}: {error}"
            );
        }
        if !libc::WIFSTOPPED(status) {
            // Already reaped by waitpid: forget the child rather than wait again.
            std::mem::forget(held);
            panic!(
                "worker {test} ended before its fault point: {}",
                ExitStatus::from_raw(status)
            );
        }
        held
    }

    /// The worker's process id.
    pub fn id(&self) -> u32 {
        self.child.as_ref().expect("a held worker").id()
    }

    /// Kills the stopped worker and returns how it ended.
    pub fn kill(mut self) -> ExitStatus {
        let mut child = self.child.take().expect("a held worker");
        child.kill().expect("the held worker is killed");
        child.wait().expect("the held worker is reaped")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _cleanup = child.kill();
            let _cleanup = child.wait();
        }
    }
}
