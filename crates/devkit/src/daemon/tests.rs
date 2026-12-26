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

#[test]
fn group_cleanup_survives_the_leader() {
    use std::io::BufRead;
    use std::process::Stdio;

    for graceful in [true, false] {
        // The worker announces itself only after installing SIG_IGN. The
        // leader exits successfully on TERM without waiting for the worker.
        let mut daemon = Daemon::group(
            Command::new("sh")
                .args([
                    "-c",
                    r#"trap 'exit 0' TERM
sh -c 'trap "" TERM; echo $$; exec sleep 60' &
wait"#,
                ])
                .stdout(Stdio::piped()),
        )
        .unwrap();
        let mut pid = String::new();
        io::BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut pid)
            .unwrap();
        let worker = ProcessExit::watch(pid.trim().parse().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        if graceful {
            let error = daemon.stop(deadline).unwrap_err();
            assert!(error.to_string().contains("left a process"), "{error}");
            assert!(daemon.wait().unwrap().success());
        } else {
            daemon.kill().unwrap();
            daemon.wait().unwrap();
            drop(daemon);
        }
        worker.wait_until(Some(deadline)).unwrap();
    }
}

#[test]
fn group_stop_accepts_a_clean_exit() {
    use std::io::Read;
    let mut daemon = Daemon::group(
        Command::new("sh")
            .args(["-c", "trap 'exit 0' TERM; echo ready; read input"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped()),
    )
    .unwrap();
    daemon
        .stdout
        .take()
        .unwrap()
        .read_exact(&mut [0; 6])
        .unwrap();
    let _input = daemon.stdin.take().unwrap();
    assert!(
        daemon
            .stop(Instant::now() + Duration::from_secs(10))
            .unwrap()
            .success()
    );
}
