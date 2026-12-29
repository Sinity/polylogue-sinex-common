//! MCP tools as access tiers: each tool offers its own rows, the rows of
//! every tool below it and the step verbs within its access, and a call that
//! needs more is refused with the tool that can run it.
use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Serialize, Deserialize, JsonSchema)]
struct Rows {
    selection: Option<String>,
    #[serde(default)]
    steps: Vec<Value>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Empty {}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Flag {
    #[serde(default)]
    all: bool,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Text {
    text: String,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Setting {
    key: Option<String>,
    value: Option<String>,
}

fn family(
    name: &str,
    access: Access,
    open_world: bool,
    idempotent: bool,
    destructive: bool,
) -> ToolFamily {
    ToolFamily {
        name: name.into(),
        access,
        description: format!("The {name} tier"),
        open_world,
        idempotent,
        destructive,
    }
}

fn verbs() -> StepDeclarations {
    let mut steps = StepDeclarations::default();
    steps.declare::<Flag>("read", Access::Read, vec![]).unwrap();
    steps
        .declare::<Text>(
            "note",
            Access::Write,
            vec![ArgumentSpec::new("text", ArgumentForm::Positional, "text")],
        )
        .unwrap();
    steps
        .declare::<Text>(
            "send",
            Access::Permanent,
            vec![ArgumentSpec::new("text", ArgumentForm::Positional, "text")],
        )
        .unwrap();
    steps
        .declare::<Flag>("wipe", Access::Write, vec![])
        .unwrap();
    steps.person_only("wipe").unwrap();
    steps
}

fn tier_builder(steps: StepDeclarations) -> DeclarationsBuilder {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare_tool(family("read", Access::Read, false, true, true))
        .unwrap();
    builder
        .declare_tool(family("write", Access::Write, false, true, true))
        .unwrap();
    builder
        .declare_tool(family("act", Access::Permanent, true, false, false))
        .unwrap();
    builder
        .declare::<Rows, Value>(
            OperationSpec::request("rows", &["rows"], "read", "Read rows", "Selected rows"),
            |value, _| value.to_string(),
        )
        .unwrap();
    builder.declare_steps("rows", "steps", steps).unwrap();
    builder
        .declare::<Empty, Value>(
            OperationSpec::request("status", &["status"], "read", "Status", "Health"),
            |value, _| value.to_string(),
        )
        .unwrap();
    let mut forget = OperationSpec::request("forget", &["forget"], "write", "Forget", "Retract");
    forget.access = Access::Write;
    builder
        .declare::<Empty, Value>(forget, |value, _| value.to_string())
        .unwrap();
    // Reading a setting is a read; giving a value writes it.
    builder
        .declare::<Setting, Value>(
            OperationSpec::request("setting", &["setting"], "write", "Setting", "Settings"),
            |value, _| value.to_string(),
        )
        .unwrap();
    builder
        .declare_argument_access("setting", "value", Access::Write, |value| !value.is_null())
        .unwrap();
    builder.set_tool_default("read", "rows").unwrap();
    builder
}

fn declarations() -> Arc<OperationDeclarations> {
    tier_builder(verbs()).finish()
}

#[test]
fn fresh_ids_only_for_calls_whose_writes_all_set_state() {
    fn generate() -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        format!("state-{}", NEXT.fetch_add(1, Ordering::Relaxed))
    }

    let mut steps = verbs();
    for verb in ["tag", "untag"] {
        steps.declare::<Flag>(verb, Access::Write, vec![]).unwrap();
        steps.sets_state(verb).unwrap();
    }
    assert!(steps.sets_state("read").is_err());
    assert!(steps.sets_state("missing").is_err());
    let ordinary = tier_builder(steps.clone()).finish();
    let mut builder = tier_builder(steps);
    assert!(
        builder
            .state_request_ids("missing", |_| true, generate)
            .is_err()
    );
    for operation in ["rows", "forget"] {
        builder
            .state_request_ids(operation, |_| true, generate)
            .unwrap();
    }
    builder
        .state_request_ids("setting", |args| args["value"] != "toggle", generate)
        .unwrap();
    let table = builder.finish();
    let tag = json!({"verb":"tag"});
    let untag = json!({"verb":"untag"});
    let read = json!({"verb":"read"});
    let note = json!({"verb":"note", "text":"example"});
    let send = json!({"verb":"send", "text":"example"});
    let rows = |steps: Value| json!({"operation":"rows","arguments":{"steps":steps}});
    for http in [false, true] {
        let parse = |call: Value| {
            if http {
                table.parse_http_call(call, &Author::Operator)
            } else {
                table.parse_mcp_call_as("example_act", call, &Author::Operator)
            }
            .unwrap()
            .request_id
        };
        let first = parse(rows(json!([tag])));
        let second = parse(rows(json!([untag])));
        let third = parse(rows(json!([tag])));
        assert_ne!(first, second);
        assert_ne!(first, third);
        for mut call in [
            rows(json!([read, tag])),
            rows(json!([untag])),
            rows(json!([tag, untag])),
            json!({"operation":"setting","arguments":{"value":"on"}}),
            json!({"operation":"forget","arguments":{}}),
        ] {
            let id = parse(call.clone());
            assert!(id.starts_with("state-"));
            assert_ne!(parse(call.clone()), id);
            call["request_id"] = json!(id);
            assert_eq!(parse(call), id);
        }
        for call in [
            rows(json!([])),
            rows(json!([read])),
            rows(json!([note])),
            rows(json!([tag, note])),
            rows(json!([send, tag])),
            json!({"operation":"setting","arguments":{}}),
            json!({"operation":"setting","arguments":{"value":"toggle"}}),
        ] {
            let old = ordinary
                .parse_http_call(call.clone(), &Author::Operator)
                .unwrap();
            assert_eq!(parse(call.clone()), old.request_id);
            assert_eq!(parse(call), old.request_id);
        }
    }
    let proxy = |steps| {
        table
            .parse_mcp_proxy_call("example_act", rows(steps))
            .unwrap()
            .request_id
    };
    assert!(proxy(json!([tag])).starts_with("state-"));
    assert_eq!(proxy(json!([note])), proxy(json!([note])));
    assert!(proxy(json!([tag, note])).starts_with(DERIVED_REQUEST));
    let implicit = rows(json!([tag]));
    assert_eq!(
        ordinary
            .parse_mcp_call("example_act", implicit.clone())
            .unwrap(),
        ordinary.parse_mcp_call("example_act", implicit).unwrap()
    );
}

fn tool<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools.iter().find(|tool| tool["name"] == name).unwrap()
}

#[test]
fn each_tier_offers_the_rows_and_verbs_at_or_below_its_access() {
    let tools = declarations().mcp_tools();
    let offered = |name: &str| {
        let input = &tool(&tools, name)["inputSchema"]["properties"];
        (
            input["operation"]["enum"].clone(),
            input["arguments"]["properties"]["steps"]["items"]["properties"]["verb"]["enum"]
                .clone(),
        )
    };
    assert_eq!(
        offered("example_read"),
        (json!(["rows", "status", "setting"]), json!(["read"]))
    );
    assert_eq!(
        offered("example_write"),
        (
            json!(["rows", "status", "forget", "setting"]),
            json!(["read", "note"])
        )
    );
    assert_eq!(
        offered("example_act"),
        (
            json!(["rows", "status", "forget", "setting"]),
            json!(["read", "note", "send"])
        )
    );
    // Each tier names its default through the read tier's, so no call has to
    // name its operation.
    for name in ["example_read", "example_write", "example_act"] {
        assert_eq!(
            tool(&tools, name)["inputSchema"]["required"],
            json!(["arguments"])
        );
    }
    // Hints: read-only from the tier; the rest as declared, a writing tier's
    // idempotent and destructive hints sent only where they differ from the
    // protocol's defaults.
    assert_eq!(
        tool(&tools, "example_read")["annotations"],
        json!({"readOnlyHint": true, "openWorldHint": false})
    );
    assert_eq!(
        tool(&tools, "example_write")["annotations"],
        json!({"readOnlyHint": false, "idempotentHint": true, "openWorldHint": false})
    );
    assert_eq!(
        tool(&tools, "example_act")["annotations"],
        json!({"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true})
    );
}

#[test]
fn a_call_that_needs_more_names_the_tool_that_can_run_it() {
    let declarations = declarations();
    let parse = |tool: &str, arguments: Value| declarations.parse_mcp_call(tool, arguments);
    let note = json!({"arguments": {"selection": "x", "steps": [{"verb": "note", "text": "t"}]}});
    let refused = parse("example_read", note.clone()).unwrap_err();
    assert_eq!(refused.kind, FailureKind::Refused);
    assert_eq!(
        refused.message,
        "rows with these arguments needs example_write"
    );
    assert_eq!(
        refused.hint.as_deref(),
        Some("call example_write with the same request")
    );
    let Some(Suggestion::Request(ready)) = refused.suggestion() else {
        panic!("a ready call: {refused:?}")
    };
    assert!(
        declarations
            .follow_up(Via::Mcp, ready)
            .unwrap()
            .starts_with("example_write ")
    );
    // The write tier runs it, as the read tier's default row.
    let written = parse("example_write", note.clone()).unwrap();
    assert_eq!(written.operation, "rows");
    // The request's identity is its row's home tool's, so a retry on a
    // larger tool, or over HTTP, repeats the same request.
    assert_eq!(parse("example_act", note.clone()).unwrap(), written);
    let mut http = note;
    http["operation"] = json!("rows");
    assert_eq!(
        declarations
            .parse_http_call(http, &Author::UnidentifiedAgent)
            .unwrap(),
        written
    );
    let send = json!({"arguments": {"steps": [{"verb": "send", "text": "t"}]}});
    assert_eq!(
        parse("example_write", send.clone()).unwrap_err().message,
        "rows with these arguments needs example_act"
    );
    assert!(parse("example_act", send).is_ok());
    // A row of a higher tier is not offered below it.
    assert!(
        parse(
            "example_read",
            json!({"operation": "forget", "arguments": {}})
        )
        .unwrap_err()
        .message
        .starts_with("forget is not an operation of this tool")
    );
    assert!(
        parse(
            "example_act",
            json!({"operation": "forget", "arguments": {}})
        )
        .is_ok()
    );
    // A verb only a person runs is refused on every tool.
    let wipe = json!({"arguments": {"steps": [{"verb": "wipe"}]}});
    assert_eq!(
        parse("example_act", wipe).unwrap_err().kind,
        FailureKind::Refused
    );
}

#[test]
fn an_argument_that_needs_more_is_offered_and_checked_by_the_tools_that_may_give_it() {
    let declarations = declarations();
    let tools = declarations.mcp_tools();
    let fields = |name: &str| {
        let mut fields: Vec<String> = tool(&tools, name)["inputSchema"]["properties"]["arguments"]
            ["properties"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|field| ["key", "value"].contains(&field.as_str()))
            .cloned()
            .collect();
        fields.sort();
        fields
    };
    assert_eq!(fields("example_read"), ["key"]);
    assert_eq!(fields("example_write"), ["key", "value"]);
    assert_eq!(fields("example_act"), ["key", "value"]);
    let parse = |tool: &str, arguments: Value| declarations.parse_mcp_call(tool, arguments);
    let read = json!({"operation": "setting", "arguments": {"key": "theme"}});
    assert_eq!(parse("example_read", read).unwrap().operation, "setting");
    let write = json!({"operation": "setting", "arguments": {"key": "theme", "value": "dark"}});
    let refused = parse("example_read", write.clone()).unwrap_err();
    assert_eq!(refused.kind, FailureKind::Refused);
    assert_eq!(
        refused.message,
        "setting with these arguments needs example_write"
    );
    assert!(parse("example_write", write).is_ok());
    // A null value is left out.
    let null = json!({"operation": "setting", "arguments": {"key": "theme", "value": null}});
    assert!(parse("example_read", null).is_ok());
}

struct Echo(Arc<AtomicUsize>);
impl Operation for Echo {
    type Request = Rows;
    type Response = Value;
    fn execute(&self, request: Rows, _: RequestContext) -> OperationFuture<'_, Answer<Value>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Answer::ok(json!(request.steps.len())) })
    }
}

#[tokio::test]
async fn dispatch_requires_the_access_of_the_steps() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mut table = OperationTable::new(declarations());
    table.bind("rows", Echo(runs.clone())).unwrap();
    let request = |steps: Value| RunnableRequest::new("rows", json!({"steps": steps}), "r");
    let refused = table
        .call_as(
            request(json!([{"verb": "note", "text": "t"}])),
            Via::Web,
            Caller::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(refused.is_error());
    assert_eq!(runs.load(Ordering::SeqCst), 0, "refused before it ran");
    let ran = table
        .call_as(
            request(json!([{"verb": "note", "text": "t"}])),
            Via::Web,
            Caller::default().with_access(Access::Write),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(ran.value(), Some(&json!(1)));
}

struct Settings(Arc<AtomicUsize>);
impl Operation for Settings {
    type Request = Setting;
    type Response = Value;
    fn execute(&self, _: Setting, _: RequestContext) -> OperationFuture<'_, Answer<Value>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Answer::ok(json!("ok")) })
    }
}

#[tokio::test]
async fn dispatch_requires_the_access_of_the_arguments_given() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mut table = OperationTable::new(declarations());
    table.bind("setting", Settings(runs.clone())).unwrap();
    let request = |arguments: Value| RunnableRequest::new("setting", arguments, "r");
    let read = table
        .call_as(
            request(json!({"key": "theme"})),
            Via::Web,
            Caller::default(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(read.value(), Some(&json!("ok")));
    let refused = table
        .call_as(
            request(json!({"key": "theme", "value": "dark"})),
            Via::Web,
            Caller::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(refused.is_error());
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "the write was refused before it ran"
    );
}
