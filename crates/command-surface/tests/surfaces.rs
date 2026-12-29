use crate::cli::cli;
use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Read {
    text: String,
    #[serde(default)]
    wait: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Rows {
    rows: Vec<String>,
    committed: u64,
}
struct Sample {
    writes: Arc<AtomicU64>,
    active: Arc<AtomicU64>,
    write: bool,
}
struct Active(Arc<AtomicU64>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
fn sample_spec(write: bool) -> OperationSpec {
    let (name, tool) = if write {
        ("record", "write")
    } else {
        ("read", "rows")
    };
    OperationSpec {
        failures: vec![FailureKind::BadValue],
        access: if write { Access::Write } else { Access::Read },
        ..OperationSpec::request(
            name,
            &[name],
            tool,
            "Read synthetic rows",
            "Read a reference's typed rows",
        )
    }
}
fn sample_render_text(response: &Rows, _style: TextStyle) -> String {
    format!("{}\n", response.rows.join("\n"))
}
impl Operation for Sample {
    type Request = Read;
    type Response = Rows;

    fn execute(&self, request: Read, context: RequestContext) -> OperationFuture<'_, Answer<Rows>> {
        Box::pin(async move {
            self.active.fetch_add(1, Ordering::SeqCst);
            let _active: Active = Active(self.active.clone());
            context.progress("scan", 42, None).unwrap();
            if request.wait {
                std::future::pending::<()>().await;
            }
            if request.text == "invalid" {
                return Answer::error(Failure::new(FailureKind::BadValue, "synthetic bad value"));
            }
            if request.text == "reasoned" {
                return Answer::error(
                    Failure::new(FailureKind::BadValue, "the window is wider than 30 days")
                        .with_reason(
                            FailureReason::new("window_too_wide")
                                .with_field("limit_days", json!(30))
                                .with_field("asked", json!("90d")),
                        ),
                );
            }
            if request.text == "product-error" {
                let mut error = Failure::new(FailureKind::BadValue, "synthetic product error");
                error.code = Some("invalid_sample".into());
                return Answer::error(error);
            }
            if request.text == "identity" {
                return Answer::ok(Rows {
                    rows: vec![
                        context
                            .caller()
                            .identity::<String>()
                            .cloned()
                            .unwrap_or_default(),
                    ],
                    committed: 0,
                });
            }
            let committed = if self.write {
                self.writes.fetch_add(1, Ordering::SeqCst) + 1
            } else {
                0
            };
            let rows = Rows {
                rows: if request.text == "empty" {
                    vec![]
                } else {
                    vec![request.text.clone()]
                },
                committed,
            };
            match request.text.as_str() {
                "empty" => Answer::empty(rows),
                "degraded" => Answer::degraded(rows, vec!["one synthetic source".into()]),
                _ => Answer::ok(rows),
            }
        })
    }
}
fn declarations() -> DeclarationsBuilder {
    let mut deadlines = Deadlines::default();
    deadlines.set(LatencyClass::Read, Some(Duration::from_millis(10)));
    let mut declarations = OperationDeclarations::builder("example", deadlines);
    for option in RequestOption::ALL {
        declarations.accept(option);
    }
    for (name, description) in [("rows", "Read synthetic rows"), ("write", "Record rows")] {
        declarations
            .declare_tool(ToolFamily {
                name: name.into(),
                access: if name == "write" {
                    command_surface::Access::Write
                } else {
                    command_surface::Access::Read
                },
                description: description.into(),
                open_world: false,
                idempotent: true,
                destructive: true,
            })
            .unwrap();
    }
    for write in [false, true] {
        declarations
            .declare::<Read, Rows>(sample_spec(write), sample_render_text)
            .unwrap();
    }
    declarations
}
fn table_with_declarations(declarations: DeclarationsBuilder) -> (OperationTable, Arc<AtomicU64>) {
    let writes = Arc::new(AtomicU64::new(0));
    let active = Arc::new(AtomicU64::new(0));
    let mut table = OperationTable::new(declarations.finish());
    for write in [false, true] {
        table
            .bind(
                if write { "record" } else { "read" },
                Sample {
                    writes: writes.clone(),
                    active: active.clone(),
                    write,
                },
            )
            .unwrap();
    }
    (table, active)
}
fn table() -> (OperationTable, Arc<AtomicU64>) {
    table_with_declarations(declarations())
}

fn request(text: &str) -> RunnableRequest {
    RunnableRequest {
        operation: "read".into(),
        arguments: json!({"text":text}),
        request_id: "r-1".into(),
        deadline: Deadline::None,
        budget_tokens: command_surface::TokenBudget::Default,
        cursor: None,
        fresh: false,
        format: Format::Text,
    }
}
async fn http(table: &OperationTable, request: &RunnableRequest) -> http::Response<Vec<u8>> {
    table
        .http(
            http::Request::post("/v1/read")
                .header("content-type", "application/json")
                .body(serde_json::to_vec(request).unwrap())
                .unwrap(),
            CancellationToken::new(),
        )
        .await
}
/// The MCP call of `request` asking for rows as JSON, so its structured
/// content is the whole answer.
async fn mcp(table: &OperationTable, request: &RunnableRequest) -> Value {
    let mut arguments = serde_json::to_value(request).unwrap();
    arguments.as_object_mut().unwrap().remove("operation");
    arguments["format"] = json!("json");
    let mut reply = crate::mcp(table, "example_rows", arguments).await;
    // Only MCP measures the text it shows a model; the rest of the answer
    // is the same on every surface.
    if let Some(structured) = reply["structuredContent"].as_object_mut() {
        assert!(structured.remove("used_tokens").is_some());
    }
    reply
}

#[tokio::test]
async fn surface_parity_and_typed_output_schema() {
    let (table, _) = table();
    for text in ["hello", "invalid", "reasoned", "001", "empty", "degraded"] {
        let request = request(text);
        let expected = table
            .call(request.clone(), Via::Cli, CancellationToken::new())
            .await;
        let cli = cli(
            &table,
            &["read", "--text", text, "--deadline", "none", "--json"].map(str::to_string),
            "r-1",
            CancellationToken::new(),
        )
        .await;
        assert_eq!(
            serde_json::from_str::<Answer<Value>>(&cli.stdout).unwrap(),
            expected
        );
        assert_eq!(cli.stderr, "");
        assert_eq!(cli.exit_code, expected.exit_code());
        let http = http(&table, &request).await;
        assert_eq!(http.status().as_u16(), expected.http_status().unwrap());
        assert_eq!(
            serde_json::from_slice::<Answer<Value>>(http.body()).unwrap(),
            expected
        );
        let mcp = mcp(&table, &request).await;
        assert_eq!(
            mcp["structuredContent"],
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(mcp["isError"], expected.is_error());
    }
    let tool = &table.mcp_tools()[0];
    assert_eq!(tool["name"], "example_rows");
    assert!(tool.get("outputSchema").is_none());
    assert!(
        tool["inputSchema"]["properties"]["arguments"]["properties"]
            .get("text")
            .is_some()
    );
    assert_eq!(table.complete("re"), vec!["read", "record"]);
}

#[tokio::test]
async fn a_failure_carries_its_reason_on_every_surface_and_its_sentence_in_text() {
    let (table, _) = table();
    let reason = json!({"name": "window_too_wide", "fields": {"limit_days": 30, "asked": "90d"}});
    let json_cli = cli(
        &table,
        &["read", "--text", "reasoned", "--json"].map(str::to_string),
        "r-1",
        CancellationToken::new(),
    )
    .await;
    let printed: Value = serde_json::from_str(&json_cli.stdout).unwrap();
    assert_eq!(printed["error"]["reason"], reason);
    assert_eq!(
        printed["error"]["message"],
        "the window is wider than 30 days"
    );
    let request = request("reasoned");
    let over_http: Value = serde_json::from_slice(http(&table, &request).await.body()).unwrap();
    assert_eq!(over_http["error"]["reason"], reason);
    let over_mcp = mcp(&table, &request).await;
    assert_eq!(over_mcp["structuredContent"]["error"]["reason"], reason);
    let text_cli = cli(
        &table,
        &["read", "--text", "reasoned"].map(str::to_string),
        "r-1",
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        text_cli.stderr,
        "error (bad_value): the window is wider than 30 days\n"
    );
    let unreasoned = serde_json::to_value(Failure::new(FailureKind::BadValue, "plain")).unwrap();
    assert!(unreasoned.get("reason").is_none(), "{unreasoned}");
}

#[tokio::test(start_paused = true)]
async fn timeout_never_partial_and_any_caller_lifts_deadline() {
    let (table, active) = table();
    let mut request = request("waiting");
    request.arguments["wait"] = json!(true);
    request.deadline = Deadline::Default;
    for origin in [Via::Cli, Via::Hook, Via::Web, Via::Mcp] {
        let answer = table
            .call(request.clone(), origin, CancellationToken::new())
            .await;
        let error = answer.failure().expect("deadline returned rows");
        assert_eq!(error.kind, FailureKind::Timeout);
        assert!(error.message.contains("42 rows"));
        assert_eq!(
            answer.envelope.next.last().unwrap().request.deadline,
            Deadline::None
        );
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }
    request.deadline = Deadline::None;
    let cancellation = CancellationToken::new();
    let call = table.call(request.clone(), Via::Mcp, cancellation.clone());
    tokio::pin!(call);
    tokio::select! {biased;_= &mut call=>panic!("lifted request ended"),_=tokio::time::sleep(Duration::from_secs(1000))=>{}}
    cancellation.cancel();
    let answer = call.await;
    assert_eq!(answer.exit_code(), 7);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(table.connection_timeout(&request), None);
    request.deadline = Deadline::Milliseconds(11);
    assert_eq!(
        table.connection_timeout(&request),
        Some(Duration::from_millis(61))
    );
}

#[tokio::test]
async fn dropping_a_call_stops_its_work() {
    let (table, active) = table();
    let mut request = request("wait");
    request.arguments["wait"] = json!(true);
    {
        let call = table.call(request, Via::Cli, CancellationToken::new());
        tokio::pin!(call);
        tokio::select! {biased;_=&mut call=>panic!("the request ended"),_=tokio::task::yield_now()=>{}}
        assert_eq!(active.load(Ordering::SeqCst), 1);
    }
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn malformed_envelopes_have_one_failure_and_no_authorship() {
    let (table, _) = table();
    let mut value = serde_json::to_value(request("hello")).unwrap();
    value["author"] = json!("forged");
    assert!(serde_json::from_value::<RunnableRequest>(value).is_err());
    let mut request = request("hello");
    request.arguments["unknown"] = json!(true);
    let expected = table
        .call(request.clone(), Via::Cli, CancellationToken::new())
        .await;
    assert_eq!(expected.exit_code(), 2);
    assert_eq!(
        serde_json::from_slice::<Answer<Value>>(http(&table, &request).await.body()).unwrap(),
        expected
    );
    assert_eq!(
        mcp(&table, &request).await["structuredContent"],
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn one_kind_one_exit_independent_table() {
    let expected = [
        ("invalid_query", 2, Some(400)),
        ("unknown_field", 2, Some(400)),
        ("bad_value", 2, Some(400)),
        ("not_a_query", 2, Some(400)),
        ("bad_request", 2, Some(400)),
        ("ambiguous", 2, Some(400)),
        ("stale_cursor", 2, Some(400)),
        ("not_built", 2, Some(501)),
        ("not_configured", 2, Some(501)),
        ("not_yet_available", 2, Some(501)),
        ("refused", 3, Some(403)),
        ("not_found", 4, Some(404)),
        ("conflict", 4, Some(409)),
        ("io", 4, Some(500)),
        ("internal", 4, Some(500)),
        ("stopped_early", 5, Some(500)),
        ("not_running", 6, Some(503)),
        ("timeout", 7, Some(504)),
        ("cancelled", 7, None),
    ];
    assert_eq!(FailureKind::ALL.len(), expected.len());
    for (kind, (name, exit, http)) in FailureKind::ALL.into_iter().zip(expected) {
        assert_eq!(kind.name(), name);
        assert_eq!(serde_json::to_value(kind).unwrap(), name);
        assert_eq!(kind.mapping(), (exit, http));
    }
    assert!(!Failure::new(FailureKind::Internal, "broken invariant").retryable);
    // Outcomes are not failures: empty and degraded answers carry a value.
    assert_eq!(Answer::empty(json!([])).exit_code(), 1);
    assert_eq!(
        Answer::degraded(json!([1]), vec!["one source".into()]).exit_code(),
        5
    );
    for outcome in ["empty", "degraded"] {
        assert!(serde_json::from_value::<FailureKind>(json!(outcome)).is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn every_surface_times_out_without_partial_rows() {
    let (table, active) = table();
    let mut request = request("wait");
    request.arguments["wait"] = json!(true);
    request.deadline = Deadline::Default;
    // The command line asks with `--json`, and a follow-up keeps the format.
    request.format = Format::Json;
    let cli = cli(
        &table,
        &["read", "--text", "wait", "--wait", "true", "--json"].map(str::to_string),
        "r-1",
        CancellationToken::new(),
    )
    .await;
    let expected: Answer<Value> = serde_json::from_str(&cli.stdout).unwrap();
    assert_eq!(cli.exit_code, 7);
    let http = http(&table, &request).await;
    assert_eq!(http.status(), 504);
    assert_eq!(
        serde_json::from_slice::<Answer<Value>>(http.body()).unwrap(),
        expected
    );
    assert_eq!(
        mcp(&table, &request).await["structuredContent"],
        serde_json::to_value(&expected).unwrap()
    );
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn terminal_timeout_prints_runnable_lifted_followup() {
    let (table, _) = table();
    let cli = cli(
        &table,
        &["read", "--text", "wait", "--wait", "true"].map(str::to_string),
        "request-identity",
        CancellationToken::new(),
    )
    .await;
    assert_eq!(cli.exit_code, 7);
    assert!(cli.stdout.is_empty());
    assert!(cli.stderr.contains("error (timeout: deadline_exceeded): "));
    assert!(
        cli.stderr
            .contains("--request-id request-identity --deadline none")
    );
    assert!(
        cli.stderr
            .contains("next: complete without a deadline: example read")
    );
}

#[tokio::test]
async fn ordinary_form_posts_use_the_same_request() {
    let (table, _) = table();
    let request = request("quote '&+ = λ");
    let body = serde_json::to_vec(&request)
        .unwrap()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect::<String>();
    let response = table
        .http(
            http::Request::post("/v1/read")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(format!("request={body}").into_bytes())
                .unwrap(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        serde_json::from_slice::<Answer<Value>>(response.body()).unwrap(),
        table
            .call(request, Via::Cli, CancellationToken::new())
            .await
    );
    for invalid in [
        "request=%GG",
        "request=%",
        "author=x",
        "request=%FF",
        "request=x&request=x",
    ] {
        let response = table
            .http(
                http::Request::post("/v1/read")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(invalid.as_bytes().to_vec())
                    .unwrap(),
                CancellationToken::new(),
            )
            .await;
        assert_eq!(response.status(), 400);
    }
}

#[tokio::test]
async fn trusted_identity_is_typed() {
    let (table, _) = table();
    let answer = table
        .call_as(
            request("identity"),
            Via::Web,
            Caller::authenticated("person-a", "trusted author".to_string()),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(answer.value().unwrap()["rows"], json!(["trusted author"]));
}

#[tokio::test]
async fn product_failure_codes_have_one_registered_classification() {
    let (table, _) = table();
    let request = request("product-error");
    let unregistered = table
        .call(request.clone(), Via::Cli, CancellationToken::new())
        .await;
    assert_eq!(unregistered.failure().unwrap().kind, FailureKind::Io);
    let mut declarations = declarations();
    declarations
        .register_failure_code("invalid_sample", FailureKind::BadValue)
        .unwrap();
    assert!(
        declarations
            .register_failure_code("invalid_sample", FailureKind::Refused)
            .is_err()
    );
    let (table, _) = table_with_declarations(declarations);
    let registered = table
        .call(request, Via::Cli, CancellationToken::new())
        .await;
    let registered = registered.failure().unwrap();
    assert_eq!(registered.kind, FailureKind::BadValue);
    assert_eq!(registered.code.as_deref(), Some("invalid_sample"));
}

struct Echo;
fn echo_spec() -> OperationSpec {
    OperationSpec::request(
        "echo",
        &["echo"],
        "echo",
        "Echo typed JSON",
        "Exercise arbitrary JSON arguments",
    )
}
fn echo_render_text(value: &Value, _style: TextStyle) -> String {
    value.to_string()
}
impl Operation for Echo {
    type Request = Value;
    type Response = Value;

    fn execute(&self, value: Value, _: RequestContext) -> OperationFuture<'_, Answer<Value>> {
        Box::pin(async move { Answer::ok(value) })
    }
}
#[tokio::test]
async fn arbitrary_typed_requests_are_reachable_and_string_flags_do_not_change_mode() {
    let mut declarations = declarations();
    declarations
        .declare_tool(ToolFamily {
            name: "echo".into(),
            access: command_surface::Access::Read,
            description: "Echo".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    declarations
        .declare::<Value, Value>(echo_spec(), echo_render_text)
        .unwrap();
    let (mut table, _) = table_with_declarations(declarations);
    table.bind("echo", Echo).unwrap();
    for value in [
        json!(true),
        json!(null),
        json!(3),
        json!(["one", "two"]),
        json!("string"),
    ] {
        let cli = cli(
            &table,
            &[
                "echo".into(),
                "--request".into(),
                value.to_string(),
                "--json".into(),
            ],
            "id",
            CancellationToken::new(),
        )
        .await;
        let answer: Answer<Value> = serde_json::from_str(&cli.stdout).unwrap();
        assert_eq!(answer.value(), Some(&value));
    }
    let cli = cli(
        &table,
        &["read", "--text", "--json"].map(str::to_string),
        "id",
        CancellationToken::new(),
    )
    .await;
    assert_eq!(cli.stdout, "--json\n");
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
struct EngineFailure {
    code: String,
    kind: FailureKind,
}
fn engine_failure(request: EngineFailure) -> Answer<Value> {
    Answer::error(Failure::new(request.kind, "synthetic native error").with_code(request.code))
}
struct NativeError;
impl Operation for NativeError {
    type Request = EngineFailure;
    type Response = Value;
    fn accepts_native_failure_code(&self, code: &str, kind: FailureKind) -> bool {
        (code == "42501" && kind == FailureKind::Refused) || code == "registered"
    }
    fn execute(
        &self,
        request: EngineFailure,
        _: RequestContext,
    ) -> OperationFuture<'_, Answer<Value>> {
        Box::pin(async move { engine_failure(request) })
    }
}
struct OrdinaryError;
impl Operation for OrdinaryError {
    type Request = EngineFailure;
    type Response = Value;
    fn execute(
        &self,
        request: EngineFailure,
        _: RequestContext,
    ) -> OperationFuture<'_, Answer<Value>> {
        Box::pin(async move { engine_failure(request) })
    }
}
#[tokio::test]
async fn native_codes_belong_only_to_the_accepting_operation_and_static_codes_keep_their_kind() {
    let mut declarations = declarations();
    declarations
        .register_failure_code("registered", FailureKind::Refused)
        .unwrap();
    for name in ["native-error", "ordinary-error", "native-undeclared"] {
        let mut spec = OperationSpec::request(
            name,
            &[name],
            "rows",
            "Return an engine error",
            "Keep native diagnostics",
        );
        spec.failures = if name == "native-undeclared" {
            vec![FailureKind::BadValue]
        } else {
            vec![FailureKind::Refused, FailureKind::BadValue]
        };
        declarations
            .declare::<EngineFailure, Value>(spec, |value, _| value.to_string())
            .unwrap();
    }
    let (mut table, _) = table_with_declarations(declarations);
    table.bind("native-error", NativeError).unwrap();
    table.bind("ordinary-error", OrdinaryError).unwrap();
    table.bind("native-undeclared", NativeError).unwrap();
    for (operation, code, kind, expected) in [
        (
            "native-error",
            "42501",
            FailureKind::Refused,
            FailureKind::Refused,
        ),
        (
            "ordinary-error",
            "42501",
            FailureKind::Refused,
            FailureKind::Io,
        ),
        (
            "native-undeclared",
            "42501",
            FailureKind::Refused,
            FailureKind::Io,
        ),
        (
            "native-error",
            "unknown",
            FailureKind::Refused,
            FailureKind::Io,
        ),
        (
            "native-error",
            "42501",
            FailureKind::BadValue,
            FailureKind::Io,
        ),
        (
            "native-error",
            "registered",
            FailureKind::Refused,
            FailureKind::Refused,
        ),
        (
            "native-error",
            "registered",
            FailureKind::BadValue,
            FailureKind::Io,
        ),
    ] {
        let request = RunnableRequest::new(
            operation,
            json!({"code":code,"kind":kind}),
            "synthetic-error",
        );
        let answer = table
            .call(request, Via::Cli, CancellationToken::new())
            .await;
        let failure = answer.failure().unwrap();
        assert_eq!(failure.kind, expected, "{operation}/{code}: {failure:?}");
        if expected == kind {
            assert_eq!(failure.code.as_deref(), Some(code));
        }
    }
}

#[tokio::test]
async fn the_daemon_advertises_the_same_record_contract_as_the_unbound_client() {
    let client = declarations().finish();
    let descriptions = serde_json::to_value(client.descriptions()).unwrap();
    let tools = client.mcp_tools();
    let record = &descriptions[1];
    assert_eq!(record["name"], "record");
    assert_eq!(record["command"], json!(["record"]));
    assert_eq!(record["http_route"], "/v1/record");
    assert_eq!(record["access"], "write");
    assert_eq!(record["tool"], "write");
    assert_eq!(record["inputSchema"]["required"], json!(["text"]));
    assert_eq!(
        record["outputSchema"]["$defs"]["Rows"]["properties"]["rows"]["items"]["type"],
        "string"
    );
    assert_eq!(tools[1]["name"], "example_write");
    let schema = &tools[1]["inputSchema"];
    assert_eq!(schema["required"], json!(["operation", "arguments"]));
    assert_eq!(
        schema["properties"]["operation"]["enum"],
        json!(["read", "record"])
    );
    assert_eq!(
        schema["properties"]["arguments"]["properties"],
        json!({"text": {"type": "string"}, "wait": {"type": "boolean"}})
    );

    let (daemon, _) = table();
    daemon.check_bound().unwrap();
    let listing = daemon
        .http(
            http::Request::get("/v1/commands").body(vec![]).unwrap(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(listing.status(), 200);
    assert_eq!(
        serde_json::from_slice::<Value>(listing.body()).unwrap(),
        descriptions
    );
    assert_eq!(daemon.mcp_tools(), tools);
}

#[tokio::test]
async fn proxy_and_author_aware_clients_agree_on_record_admission_and_result() {
    let client = declarations().finish();
    // An explicit ID denotes the same call even when the proxy cannot identify its author.
    let call = json!({
        "operation": "record", "arguments": {"text": "001"},
        "request_id": "record-1", "format": "json", "deadline": null
    });
    let proxy = client
        .parse_mcp_proxy_call("example_write", call.clone())
        .unwrap();
    let direct = client
        .parse_mcp_call_as("example_write", call, &Author::UnidentifiedAgent)
        .unwrap();
    let cli = client
        .parse_cli(
            &["record", "--text", "001", "--json", "--deadline", "none"].map(str::to_string),
            "record-1",
        )
        .unwrap()
        .request;
    assert_eq!(proxy, cli);
    assert_eq!(direct, cli);

    let mut daemon = OperationTable::new(client.clone());
    let writes = Arc::new(AtomicU64::new(0));
    let handler = |write| Sample {
        writes: writes.clone(),
        active: Arc::default(),
        write,
    };
    daemon.bind("read", handler(false)).unwrap();
    assert_eq!(
        daemon.check_bound().unwrap_err(),
        Failure::new(
            FailureKind::NotConfigured,
            "declared operations have no handler: record"
        )
    );
    let missing = daemon
        .call(proxy.clone(), Via::Mcp, CancellationToken::new())
        .await;
    assert_eq!(
        missing.outcome,
        Outcome::Error(Failure::new(
            FailureKind::NotFound,
            "unknown operation record"
        ))
    );

    daemon.bind("record", handler(true)).unwrap();
    daemon.check_bound().unwrap();
    let refused = daemon
        .call(direct.clone(), Via::Mcp, CancellationToken::new())
        .await;
    assert_eq!(
        refused.outcome,
        Outcome::Error(Failure::new(
            FailureKind::Refused,
            "record needs write access"
        ))
    );
    assert_eq!(writes.load(Ordering::SeqCst), 0);

    // Dispatch the write once. Both client renderers receive the same daemon answer.
    let answer = daemon
        .call_as(
            proxy.clone(),
            Via::Mcp,
            Caller::default().with_access(Access::Write),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert_eq!(
        answer.outcome,
        Outcome::Ok(json!({"rows":["001"], "committed":1}))
    );
    client.validate_answer("record", &answer).unwrap();
    for answer in [missing, refused, answer] {
        let mut direct_result = client.mcp_result(Some(&direct), answer.clone());
        let proxy_result = mcp_tool_result(proxy.format, String::new(), &answer);
        for result in [&direct_result, &proxy_result] {
            assert_eq!(result["isError"], answer.is_error());
            assert_eq!(
                serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
                result["structuredContent"]
            );
        }
        // Only the declaration renderer measures the text it builds.
        assert!(
            direct_result["structuredContent"]
                .as_object_mut()
                .unwrap()
                .remove("used_tokens")
                .is_some()
        );
        assert_eq!(
            direct_result["structuredContent"],
            proxy_result["structuredContent"]
        );
        assert_eq!(
            proxy_result["structuredContent"],
            serde_json::to_value(answer).unwrap()
        );
    }
}
