//! Child daemons of tests and of `cargo xtask run`: they die with their parent.

use std::io;
use std::process::{Child, Command, ExitStatus, Output};
use std::time::Instant;

/// Makes `command`'s process die with the calling thread: on Linux, a forced
/// exit of the parent, which runs no cleanup, also kills the child. Normal
/// shutdown still belongs to the caller.
pub fn die_with_parent(command: &mut Command) -> &mut Command {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: the post-fork callback only calls these Linux syscalls and
        // constructs allocation-free OS errors. It takes no inherited locks.
        // The PID check closes the race where the parent dies before prctl.
        #[allow(unsafe_code)]
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ECHILD));
                }
                Ok(())
            });
        }
    }
    command
}

/// A test or benchmark child. Drop kills and reaps it, including on panic.
/// Commands may keep their own pipes, or use [Self::logged] for long runs.
pub struct Daemon {
    child: Option<Child>,
    #[cfg(target_os = "linux")]
    group: Option<ProcessExit>,
}

impl Daemon {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        die_with_parent(command).spawn().map(|child| Self {
            child: Some(child),
            #[cfg(target_os = "linux")]
            group: None,
        })
    }

    /// Own the whole private process group, even after reaping its leader.
    /// Requires Linux group signaling through a pidfd.
    #[cfg(target_os = "linux")]
    pub fn group(command: &mut Command) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        let mut daemon = Self::spawn(command.process_group(0))?;
        let watch = ProcessExit::watch(daemon.id()).and_then(|watch| {
            watch.signal_group(0)?;
            Ok(watch)
        });
        if watch.is_err() {
            // SAFETY: the freshly spawned leader has never been reaped. This
            // is the only point where the numeric group ID is needed.
            unsafe { libc::killpg(daemon.id() as libc::pid_t, libc::SIGKILL) };
        }
        daemon.group = Some(watch?);
        Ok(daemon)
    }

    /// Append so a restart keeps the previous run's diagnostics.
    pub fn logged(command: &mut Command, log: &std::path::Path) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        Self::spawn(command.stdout(std::process::Stdio::null()).stderr(file))
    }

    pub fn wait_with_output(mut self) -> io::Result<Output> {
        self.child.take().unwrap().wait_with_output()
    }

    /// Never signal a recycled PID after a caller has observed the exit.
    pub fn signal(&mut self, signal: i32) -> io::Result<()> {
        if self.try_wait()?.is_some() {
            return Err(io::Error::other("daemon already exited"));
        }
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            return group.signal_group(signal);
        }
        // SAFETY: this unreaped child still owns the PID.
        if unsafe { libc::kill(self.id() as libc::pid_t, signal) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// On timeout the caller retains ownership for diagnostics or escalation.
    pub fn wait_until(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        drop(self.stdin.take());
        #[cfg(target_os = "linux")]
        ProcessExit::watch(self.id())?.wait_until(Some(deadline))?;
        #[cfg(not(target_os = "linux"))]
        while self.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.wait()
    }

    pub fn stop(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        self.signal(libc::SIGTERM)?;
        let status = self.wait_until(deadline)?;
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group
            && group.kill_remaining()?
        {
            return Err(io::Error::other(
                "daemon left a process in its group after SIGTERM",
            ));
        }
        Ok(status)
    }
}

impl std::ops::Deref for Daemon {
    type Target = Child;
    fn deref(&self) -> &Child {
        self.child.as_ref().unwrap()
    }
}

impl std::ops::DerefMut for Daemon {
    fn deref_mut(&mut self) -> &mut Child {
        self.child.as_mut().unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group
            && let Err(error) = group.kill_remaining()
        {
            eprintln!("killing daemon group: {error}");
        }
        if let Some(child) = &mut self.child {
            if let Err(error) = child.kill() {
                eprintln!("killing daemon: {error}");
            }
            if let Err(error) = child.wait() {
                eprintln!("reaping daemon: {error}");
            }
        }
    }
}

/// A process-exit watch opened while the process identity is known to be live.
#[cfg(target_os = "linux")]
pub struct ProcessExit(std::os::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl ProcessExit {
    #[allow(unsafe_code)]
    pub fn watch(pid: u32) -> io::Result<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: pidfd_open takes scalar arguments and returns a new owned fd.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this successful syscall returned a fresh, uniquely owned fd.
        Ok(Self(unsafe {
            std::os::fd::OwnedFd::from_raw_fd(fd as i32)
        }))
    }

    fn signal_group(&self, signal: i32) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: the owned descriptor pins the original group identity even
        // after the leader exits. No user-supplied signal information is read.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                libc::PIDFD_SIGNAL_PROCESS_GROUP,
            )
        };
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn kill_remaining(&self) -> io::Result<bool> {
        match self.signal_group(libc::SIGKILL) {
            Ok(()) => Ok(true),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Wait for the whole process, including its other threads, to exit.
    /// The test runner owns the deadline for a hung test.
    pub fn wait(self) -> io::Result<()> {
        self.wait_until(None)
    }

    fn wait_until(self, deadline: Option<Instant>) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let mut event = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let timeout = deadline.map_or(-1, |end| {
                let left = end.saturating_duration_since(Instant::now());
                left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32
            });
            // SAFETY: event is a writable pollfd and its owned fd remains open.
            let ready = unsafe { libc::poll(&mut event, 1, timeout) };
            if ready == 0 {
                if deadline.is_some_and(|end| Instant::now() >= end) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                continue;
            }
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if event.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                return Ok(());
            }
            return Err(io::Error::other(
                "process-exit watch returned unexpected readiness",
            ));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
