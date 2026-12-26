use super::*;
use std::time::Duration;

#[test]
fn test_daemon_dies_with_parent() {
    // Re-exec so no Rust code runs in a fork of the multithreaded harness.
    const MARKER: &str = "DEVKIT_DAEMON_PROBE";
    if let Some(marker) = std::env::var_os(MARKER) {
        let child = Daemon::spawn(Command::new("sleep").arg("60")).unwrap();
        std::fs::write(marker, child.id().to_string()).unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("pid");
    let mut parent = Daemon::spawn(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon::tests::test_daemon_dies_with_parent"])
            .env(MARKER, &marker),
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&marker)
            .ok()
            .and_then(|s| s.parse().ok())
        {
            break pid;
        }
        assert!(Instant::now() < end && parent.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(5));
    };
    let watch = ProcessExit::watch(pid).unwrap();
    assert_eq!(
        ProcessExit::watch(pid)
            .unwrap()
            .wait_until(Some(Instant::now()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    parent.kill().unwrap();
    parent.wait().unwrap();
    watch.wait_until(Some(end)).unwrap();
}

#[test]
fn stop_reaps_and_keeps_stderr() {
    use std::os::unix::process::ExitStatusExt;
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut child = Daemon::logged(
        Command::new("sh").args(["-c", "echo ready >&2; exec sleep 60"]),
        log.path(),
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::read(log.path()).unwrap().is_empty() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(child.stop(end).unwrap().signal(), Some(libc::SIGTERM));
    assert!(!std::path::Path::new(&format!("/proc/{}", child.id())).exists());
    assert!(child.signal(libc::SIGTERM).is_err());
    assert_eq!(std::fs::read(log.path()).unwrap(), b"ready\n");
}
