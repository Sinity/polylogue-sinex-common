use super::*;

#[test]
fn handover_file_is_unlinked_and_starts_at_the_first_byte() {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;

    #[cfg(not(target_os = "linux"))]
    let directory = tempfile::tempdir().unwrap();
    let relaunch = Relaunch {
        #[cfg(not(target_os = "linux"))]
        scratch: Some(directory.path().join("runtime")),
        ..Relaunch::default()
    };
    let pending_input = vec![b'x'; 128 * 1024];
    let session = Session {
        unread: pending_input.clone(),
        ..Default::default()
    };
    let mut file = prepare_handover(&relaunch, &session).unwrap();
    assert_eq!(file.metadata().unwrap().nlink(), 0);
    assert!(
        rustix::io::fcntl_getfd(&file)
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
    let mut inherited_input = Vec::new();
    file.read_to_end(&mut inherited_input).unwrap();
    assert_eq!(inherited_input, pending_input);
}

/// What a relaunched process reads first continues the session: the
/// client's original initialize, `initialized`, the requests
/// not answered in arrival order, then the bytes of a line not yet ended.
#[test]
fn the_handover_continues_the_session_where_the_client_is() {
    let mut session = Session::default();
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"product_read","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"product_write","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":"4","method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#,
    ] {
        session.line(format!("{line}\n").into_bytes());
    }
    // tools/list was answered.
    let session = Mutex::new(session);
    answered(&session, &Value::from("4"));
    let mut session = session.into_inner().unwrap();
    session.partial = br#"{"jsonrpc":"2.0","id":5,"me"#.to_vec();
    session.unread = br#"thod":"ping"}"#.to_vec();
    let mut bytes = Vec::new();
    session.handover(&mut bytes).unwrap();
    let handover = String::from_utf8(bytes).unwrap();
    assert_eq!(
        handover,
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"product_read","arguments":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#,
        )
    );
}

/// A cancelled inline call does not accompany the next call on handover.
#[test]
fn inline_handover_preserves_only_unanswered_requests() {
    let mut session = Session::default();
    let mut retained = Vec::new();
    for id in [1, 2] {
        let line = serde_json::json!({"jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":"product_read","_meta":{
                "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}}}});
        retained = format!("{line}\n").into_bytes();
        session.line(retained.clone());
    }
    session.line(
        br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#
            .to_vec(),
    );
    let mut bytes = Vec::new();
    session.handover(&mut bytes).unwrap();
    assert_eq!(bytes, retained);
}

/// The relaunch target is the command the environment names, else
/// the product's program on `PATH` with this process's arguments; one that is not an
/// executable file is no target.
#[test]
fn the_target_is_found_on_path_and_must_be_executable() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty");
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("product");
    std::fs::write(&program, "").unwrap();
    let relaunch = |path: &[&std::path::Path], command: Option<&str>| Relaunch {
        names: Names {
            program: "product",
            ..Names::default()
        },
        command: command.map(Into::into),
        arguments: vec!["mcp".into()],
        path: Some(std::env::join_paths(path).unwrap()),
        handover: None,
        previous: None,
        #[cfg(not(target_os = "linux"))]
        scratch: None,
    };
    // Not executable yet.
    assert_eq!(relaunch(&[&empty, &bin], None).target(), None);
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        relaunch(&[&empty, &bin], None).target(),
        Some(program.clone())
    );
    assert_eq!(relaunch(&[&empty], None).target(), None);
    assert_eq!(
        relaunch(&[&empty], Some(program.to_str().unwrap())).target(),
        Some(program.clone())
    );
}

/// Polls `future` once.
fn poll_once<F: std::future::Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(std::task::Waker::noop()))
}

/// A relaunch begins only once every admitted reply is written, and from
/// then no reply is admitted: one that comes between the last write and
/// the exec waits, so this process never writes it and its request is
/// handed over unanswered. If the relaunch does not happen, it is admitted.
#[test]
fn no_reply_is_admitted_between_the_last_write_and_the_relaunch() {
    let writes = Arc::new(Writes::default());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let _entered: tokio::runtime::EnterGuard<'_> = runtime.enter();
    let written = std::pin::pin!(writes.admit());
    let Poll::Ready(writing) = poll_once(written) else {
        panic!("a reply is admitted while no relaunch is under way");
    };
    let mut hold = std::pin::pin!(writes.hold_for_relaunch());
    assert!(
        poll_once(hold.as_mut()).is_pending(),
        "the relaunch waits for the reply being written"
    );
    drop(writing);
    assert!(
        poll_once(hold.as_mut()).is_ready(),
        "the relaunch holds once the reply is written"
    );
    // A reply handed over now, before the exec.
    let mut late = std::pin::pin!(writes.admit());
    assert!(
        poll_once(late.as_mut()).is_pending(),
        "no reply is admitted while the relaunch is under way"
    );
    writes.abandon_relaunch();
    assert!(
        poll_once(late.as_mut()).is_ready(),
        "an abandoned relaunch admits the waiting reply"
    );
}

/// A refusal is recognized whether the daemon's mismatch reaches the client
/// as a tool result or as a JSON-RPC error (completion, resource reads),
/// and the written reply carries no trace of the mark.
#[test]
fn a_refusal_is_recognized_in_both_reply_forms_and_never_written() {
    use rmcp::model::{
        CallToolResult, ContentBlock, ErrorCode, ErrorData, JsonRpcError, JsonRpcMessage,
        JsonRpcResponse, JsonRpcVersion2_0, NumberOrString, ServerResult,
    };
    let id = NumberOrString::Number(7);
    let mut text = CallToolResult::error(vec![ContentBlock::text("daemon speaks protocol 9")]);
    mark_refused(&mut text);
    let mut tool: rmcp::service::TxJsonRpcMessage<rmcp::RoleServer> =
        JsonRpcMessage::Response(JsonRpcResponse {
            jsonrpc: JsonRpcVersion2_0,
            id: id.clone(),
            result: ServerResult::CallToolResult(text),
        });
    assert!(
        take_refusal(&mut tool),
        "a marked text tool result is a refusal"
    );
    let written = serde_json::to_string(&tool).unwrap();
    assert!(!written.contains("mcp-relaunch"), "{written}");
    assert!(written.contains("daemon speaks protocol 9"), "{written}");

    let mut error = ErrorData::new(
        ErrorCode::INTERNAL_ERROR,
        "daemon speaks protocol 9",
        Some(serde_json::json!({"daemon_protocol": 9})),
    );
    mark_refused_error(&mut error);
    let mut completion: rmcp::service::TxJsonRpcMessage<rmcp::RoleServer> =
        JsonRpcMessage::Error(JsonRpcError {
            jsonrpc: JsonRpcVersion2_0,
            id: Some(id.clone()),
            error,
        });
    assert!(
        take_refusal(&mut completion),
        "a marked error reply is a refusal"
    );
    let written = serde_json::to_value(&completion).unwrap();
    assert_eq!(
        written["error"]["data"],
        serde_json::json!({"daemon_protocol": 9})
    );

    let mut bare = ErrorData::new(ErrorCode::INTERNAL_ERROR, "refused", None);
    mark_refused_error(&mut bare);
    let mut bare: rmcp::service::TxJsonRpcMessage<rmcp::RoleServer> =
        JsonRpcMessage::Error(JsonRpcError {
            jsonrpc: JsonRpcVersion2_0,
            id: Some(id.clone()),
            error: bare,
        });
    assert!(take_refusal(&mut bare));
    assert!(
        serde_json::to_value(&bare).unwrap()["error"]
            .get("data")
            .is_none()
    );

    let mut plain: rmcp::service::TxJsonRpcMessage<rmcp::RoleServer> =
        JsonRpcMessage::Error(JsonRpcError {
            jsonrpc: JsonRpcVersion2_0,
            id: Some(id),
            error: ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "other",
                Some(serde_json::json!({"x": 1})),
            ),
        });
    assert!(
        !take_refusal(&mut plain),
        "an unmarked error is not a refusal"
    );
}

/// A relaunched server is the installed program until another file is
/// installed under that name, by a link to another build or by writing the
/// file again; only a server that is not may relaunch.
#[test]
fn a_relaunched_server_is_the_installed_program_until_another_is_installed() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let build = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, name).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let installed = dir.path().join("product");
    let install = |build: &std::path::Path| {
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(build, &link).unwrap();
        std::fs::rename(&link, &installed).unwrap();
    };
    let started = |previous: Option<&str>| {
        let relaunch = Relaunch {
            command: Some(installed.clone().into()),
            previous: previous.map(Into::into),
            ..Relaunch::default()
        };
        Relaunching {
            started_as: relaunch.target().and_then(|target| Program::at(&target)),
            relaunch,
            continuation: "socket".into(),
            session: Arc::default(),
            writes: Arc::default(),
        }
    };
    let (first, second) = (build("first"), build("second"));
    install(&first);
    assert!(
        !started(None).is_installed_program(),
        "the client may have started any program"
    );
    let server = started(Some("socket"));
    assert!(server.is_installed_program());
    install(&first);
    assert!(server.is_installed_program(), "the same build again");
    install(&second);
    assert!(!server.is_installed_program());
    let next = started(Some("socket"));
    assert!(next.is_installed_program());
    std::fs::remove_file(&second).unwrap();
    assert!(!next.is_installed_program(), "nothing is installed");
    build("replacement");
    std::fs::rename(dir.path().join("replacement"), &second).unwrap();
    assert!(
        !next.is_installed_program(),
        "another file at the same path"
    );
}
