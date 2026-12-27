use super::*;
use std::io::Write;

fn info(port: u16) -> String {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    line
}

#[test]
fn starts_with_jetstream_and_cleans_up() {
    let server = Server::start().unwrap();
    assert!(server.url().starts_with("nats://127.0.0.1:"));
    let line = info(server.port);
    assert!(line.contains("\"jetstream\":true"), "{line}");
    let dir = server.owned.as_ref().unwrap().dir.clone();
    assert!(dir.join("js").exists());
    drop(server);
    assert!(!dir.exists());
}

#[test]
fn extra_config_is_applied() {
    let server = Server::start_with(&Options {
        config: "authorization { users = [ { user: a, password: b } ] }".into(),
    })
    .unwrap();
    assert!(info(server.port).contains("\"auth_required\":true"));
}

#[test]
fn a_client_can_publish_and_subscribe() {
    let server = Server::start().unwrap();
    let sub = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    let mut sub_reader = BufReader::new(sub.try_clone().unwrap());
    let mut line = String::new();
    sub_reader.read_line(&mut line).unwrap();
    (&sub)
        .write_all(b"CONNECT {\"verbose\":false}\r\nSUB demo.x 1\r\nPING\r\n")
        .unwrap();
    line.clear();
    sub_reader.read_line(&mut line).unwrap();
    assert_eq!(line, "PONG\r\n");
    let publisher = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    (&publisher)
        .write_all(b"CONNECT {\"verbose\":false}\r\nPUB demo.x 2\r\nhi\r\nPING\r\n")
        .unwrap();
    line.clear();
    sub_reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("MSG demo.x 1 2"), "{line}");
}

#[test]
fn test_prefixes_are_unique_and_follow_the_environment() {
    let server = Server::start().unwrap();
    // SAFETY of the test: nextest runs each test in its own process.
    unsafe { env::set_var(URL_VAR, server.url()) };
    let a = test_nats().unwrap();
    let b = test_nats().unwrap();
    unsafe { env::remove_var(URL_VAR) };
    assert_eq!(a.url(), server.url());
    assert_ne!(a.prefix(), b.prefix());
    assert_eq!(a.subject("events"), format!("{}.events", a.prefix()));
    assert_eq!(
        a.name("confirmed"),
        format!("{}_CONFIRMED", a.prefix()).to_ascii_uppercase()
    );
}

#[test]
fn missing_watchdog_refuses_server_start() {
    if std::env::var_os("DEVKIT_TEST_NO_SHELL").is_some() {
        let Err(error) = Server::try_start(&Options::default(), None) else {
            panic!("started a server without a watchdog");
        };
        assert!(error.contains("watchdog"), "{error}");
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let nats = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("nats-server"))
        .find(|path| path.is_file())
        .unwrap();
    std::os::unix::fs::symlink(nats, bin.path().join("nats-server")).unwrap();
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .arg("missing_watchdog_refuses_server_start")
            .env("DEVKIT_TEST_NO_SHELL", "1")
            .env("PATH", bin.path())
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn an_opened_server_keeps_its_streams() {
    let directory = tempfile::tempdir().unwrap();
    let store = directory.path().join("nats");
    let request = |server: &Server, subject: &str, body: &str| {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "CONNECT {{\"verbose\":false}}\r\nSUB reply 1\r\nPUB {subject} reply {}\r\n{body}\r\n",
            body.len()
        )
        .unwrap();
        BufReader::new(stream)
            .lines()
            .map(|line| line.unwrap())
            .find(|line| line.starts_with('{'))
            .unwrap()
    };
    let server = Server::open(&store).unwrap();
    let created = request(
        &server,
        "$JS.API.STREAM.CREATE.kept",
        r#"{"name":"kept","subjects":["kept.>"],"storage":"file"}"#,
    );
    assert!(created.contains("\"messages\":0"), "{created}");
    let stored = request(&server, "kept.one", "body");
    assert!(stored.contains("\"seq\":1"), "{stored}");
    let own = server.owned.as_ref().unwrap().dir.clone();
    drop(server);
    assert!(!own.exists());

    let server = Server::open(&store).unwrap();
    let info = request(&server, "$JS.API.STREAM.INFO.kept", "");
    assert!(info.contains("\"messages\":1"), "{info}");
}
