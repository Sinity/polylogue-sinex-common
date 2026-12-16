use super::*;
use signals::AttemptResult::{Delivered, Unknown};

fn checked(spec: OutletSettings) -> Result<Outlets, InvalidRule> {
    Outlets::new(spec, &["agent"], Loopback::Allowed)
}

fn action(program: &str) -> OutletSettings {
    OutletSettings {
        actions: BTreeMap::from([(
            "run".into(),
            RouteCommand {
                program: program.into(),
                arguments: vec![],
            },
        )]),
        ..Default::default()
    }
}

#[test]
fn outlet_config_refuses_agent_launcher() {
    let mut spec = action("/opt/bin/agent");
    assert!(checked(spec.clone()).is_err());
    spec.away_command = spec.actions.remove("run");
    assert!(checked(spec.clone()).is_err());
    spec.open_command = spec.away_command.take();
    assert!(checked(spec).is_err());
    checked(action("/opt/bin/logger")).unwrap();
}

#[test]
fn relative_program_refused() {
    assert!(checked(action("bin/send")).is_err());
}

#[test]
fn loopback_url_must_be_loopback() {
    let settings = |url: &str| OutletSettings {
        values: BTreeMap::from([("post".into(), ValueTarget::Loopback { url: url.into() })]),
        ..Default::default()
    };
    for url in [
        "http://localhost",
        "http://127.0.0.1@example.org",
        "http://name@127.0.0.1",
        "file://127.0.0.1",
        "https://192.0.2.3",
    ] {
        assert!(checked(settings(url)).is_err(), "{url}");
    }
    for url in ["https://[::1]:445/", "http://127.0.0.1:8801/post"] {
        checked(settings(url)).unwrap();
        assert!(Outlets::new(settings(url), &[], Loopback::Refused).is_err());
    }
}

#[tokio::test]
async fn file_value_replaces_atomically() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("value");
    std::fs::write(&path, b"old").unwrap();
    let mut opened = File::open(&path).unwrap();
    let outlets = checked(OutletSettings {
        values: BTreeMap::from([("file".into(), ValueTarget::File { path: path.clone() })]),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        outlets
            .value("file", b"new".to_vec(), |_, _, _| async { panic!() })
            .await,
        Delivered
    );
    assert_eq!(std::fs::read(path).unwrap(), b"new");
    let mut bytes = Vec::new();
    opened.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"old");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn delayed_file_sync_cannot_overwrite_a_newer_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("value");
    let (release, wait) = std::sync::mpsc::channel();
    let (started, entered) = tokio::sync::oneshot::channel();
    let slow = tokio::spawn(file_value(
        path.clone(),
        b"stale".to_vec(),
        Duration::from_millis(200),
        move |file| {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            file.sync_all()
        },
    ));
    entered.await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), slow)
            .await
            .unwrap()
            .unwrap(),
        Unknown
    );
    assert_eq!(
        file_value(
            path.clone(),
            b"new".to_vec(),
            Duration::from_secs(2),
            File::sync_all
        )
        .await,
        Delivered
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while std::fs::read_dir(dir.path()).unwrap().count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"new");
}

#[tokio::test]
async fn action_gets_reference_last_and_deadline() {
    let mut spec = action("/bin/sh");
    spec.actions.get_mut("run").unwrap().arguments = vec![
        "-c".into(),
        r#"test "$#" = 1 && test "$1" = "ref:with spaces""#.into(),
        "command".into(),
    ];
    assert_eq!(
        checked(spec.clone())
            .unwrap()
            .action("run", "ref:with spaces")
            .await,
        Delivered
    );
    assert_eq!(
        checked(spec.clone()).unwrap().action("run", "other").await,
        AttemptResult::NotSent("action_exit".into())
    );
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("attempts");
    spec.actions.get_mut("run").unwrap().arguments = vec![
        "-c".into(),
        r#"printf '%s' "$1" >> "$0"; exec sleep 30"#.into(),
        output.display().to_string(),
    ];
    spec.deadline_ms = 500;
    assert_eq!(checked(spec).unwrap().action("run", "ref").await, Unknown);
    assert_eq!(std::fs::read_to_string(output).unwrap(), "ref");
}
