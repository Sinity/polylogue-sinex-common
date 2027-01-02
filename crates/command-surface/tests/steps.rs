use crate::checks;
use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum View {
    Dialogue,
    Transcript,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Read {
    view: Option<View>,
    #[serde(default)]
    show: Vec<String>,
    #[serde(default)]
    include_tools: bool,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Note {
    text: String,
    r#as: Option<String>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Resume {
    r#in: Option<String>,
    #[serde(default)]
    stop_source: bool,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct Number {
    value: u64,
}

fn verbs() -> StepDeclarations {
    let mut steps = StepDeclarations::default();
    steps
        .declare::<Read>(
            "read",
            command_surface::Access::Read,
            vec![
                ArgumentSpec::new("view", ArgumentForm::Named, "Reading view"),
                ArgumentSpec::new("show", ArgumentForm::Repeated, "Message parts").delimiter(','),
                ArgumentSpec::new("include_tools", ArgumentForm::Flag, "Show tools").short('t'),
            ],
        )
        .unwrap();
    steps
        .declare::<Note>(
            "note",
            command_surface::Access::Read,
            vec![
                ArgumentSpec::new("text", ArgumentForm::Positional, "Note text"),
                ArgumentSpec::new("as", ArgumentForm::Named, "Note kind"),
            ],
        )
        .unwrap();
    steps
        .declare::<Resume>(
            "resume",
            command_surface::Access::Read,
            vec![
                ArgumentSpec::new("in", ArgumentForm::Named, "Harness"),
                ArgumentSpec::new("stop_source", ArgumentForm::Flag, "Stop source"),
            ],
        )
        .unwrap();
    steps
        .declare::<Number>(
            "number",
            command_surface::Access::Read,
            vec![ArgumentSpec::new(
                "value",
                ArgumentForm::Positional,
                "A number",
            )],
        )
        .unwrap();
    steps
}
fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Rows {
    selection: Option<String>,
    #[serde(default)]
    steps: Vec<Value>,
}
fn builder() -> DeclarationsBuilder {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare_tool(ToolFamily {
            name: "read".into(),
            access: command_surface::Access::Read,
            description: "Read synthetic rows".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    builder
        .declare::<Rows, Value>(
            OperationSpec::request("rows", &["rows"], "read", "List rows", "List selected rows"),
            |value, _| value.to_string(),
        )
        .unwrap();
    builder.declare_steps("rows", "steps", verbs()).unwrap();
    builder
}

#[test]
fn step_parser_enforces_arity() {
    let steps = verbs();
    assert_eq!(
        steps.parse_step("note", &words(&["hello world"])).unwrap(),
        json!({"verb":"note","text":"hello world"})
    );
    assert_eq!(
        steps.parse_step("note", &[]).unwrap_err().message,
        "missing TEXT"
    );
    assert_eq!(
        steps
            .parse_step("note", &words(&["one", "two"]))
            .unwrap_err()
            .message,
        "unexpected word two"
    );
    assert_eq!(
        steps
            .parse_step("read", &words(&["dialogue"]))
            .unwrap_err()
            .message,
        "unexpected word dialogue"
    );
    assert_eq!(
        steps.parse_step("note", &words(&[""])).unwrap(),
        json!({"verb":"note","text":""})
    );
}

#[test]
fn step_options_belong_to_their_step() {
    let steps = verbs();
    assert_eq!(
        steps
            .parse_step("read", &words(&["--view", "dialogue"]))
            .unwrap(),
        json!({"verb":"read","view":"dialogue"})
    );
    assert_eq!(
        steps
            .parse_step("note", &words(&["hello", "--as", "decision"]))
            .unwrap(),
        json!({"verb":"note","text":"hello","as":"decision"})
    );
    assert_eq!(
        steps
            .parse_step("read", &words(&["--as", "decision"]))
            .unwrap_err()
            .message,
        "unknown argument --as"
    );
    assert_eq!(
        steps
            .parse_step("note", &words(&["hello", "--view", "dialogue"]))
            .unwrap_err()
            .message,
        "unknown argument --view"
    );
    assert_eq!(
        steps
            .parse_step("note", &words(&["--text", "hello"]))
            .unwrap_err()
            .message,
        "unknown argument --text"
    );
    assert_eq!(
        steps
            .parse_step("read", &words(&["--json"]))
            .unwrap_err()
            .message,
        "unknown argument --json"
    );
}

#[test]
fn step_signature_renders_for_help() {
    let table = builder().finish();
    let steps = table.steps("rows", "steps").unwrap();
    assert_eq!(
        steps
            .verbs()
            .iter()
            .map(StepDeclaration::signature)
            .collect::<Vec<_>>(),
        [
            "read(view?, show?, include_tools?)",
            "note(text, as?)",
            "resume(in?, stop_source?)",
            "number(value)",
        ]
    );
    let help = table.help_for("rows").unwrap();
    assert_eq!(
        help.lines()
            .filter(|line| line.starts_with("    "))
            .collect::<Vec<_>>(),
        [
            "    read(view?, show?, include_tools?)",
            "    note(text, as?)",
            "    resume(in?, stop_source?)",
            "    number(value)",
        ]
    );
}

#[test]
fn step_names_use_cli_hyphens_and_json_underscores() {
    let steps = verbs();
    assert_eq!(
        steps
            .parse_step("resume", &words(&["--in=codex", "--stop-source"]))
            .unwrap(),
        json!({"verb":"resume","in":"codex","stop_source":true})
    );
    assert_eq!(
        steps.validate_step(&json!({"verb":"resume","in":"codex","stop_source":true})),
        Ok(())
    );
    assert_eq!(
        steps
            .validate_step(&json!({"verb":"resume","stop-source":true}))
            .unwrap_err()
            .message,
        "resume: unknown argument stop-source"
    );
    assert_eq!(
        steps
            .parse_step(
                "read",
                &words(&["-t", "--show", "text,thinking", "--show=tools"])
            )
            .unwrap(),
        json!({"verb":"read","include_tools":true,"show":["text","thinking","tools"]})
    );
}

#[test]
fn step_values_follow_the_typed_declaration() {
    let steps = verbs();
    assert_eq!(
        steps.parse_step("number", &words(&["7"])).unwrap(),
        json!({"verb":"number","value":7})
    );
    assert_eq!(
        steps
            .parse_step("number", &words(&["\"seven\""]))
            .unwrap_err()
            .kind,
        FailureKind::BadRequest
    );
    assert_eq!(
        steps
            .parse_step("read", &words(&["--view", "typo"]))
            .unwrap_err()
            .kind,
        FailureKind::BadRequest
    );
    assert_eq!(
        steps
            .validate_step(&json!({"verb":"note"}))
            .unwrap_err()
            .kind,
        FailureKind::BadRequest
    );
    assert_eq!(
        steps
            .validate_step(&json!({"verb":"read","show":[1]}))
            .unwrap_err()
            .kind,
        FailureKind::BadRequest
    );
    assert_eq!(
        steps
            .parse_step("resume", &words(&["--stop-source=false"]))
            .unwrap(),
        json!({"verb":"resume","stop_source":false})
    );
    assert_eq!(
        steps
            .parse_step(
                "read",
                &words(&["--view", "dialogue", "--view", "transcript"])
            )
            .unwrap_err()
            .message,
        "duplicate --view"
    );
}

#[test]
fn double_dash_preserves_positional_words() {
    let steps = verbs();
    assert_eq!(
        steps
            .parse_step("note", &words(&["--as", "decision", "--", "--view"]))
            .unwrap(),
        json!({"verb":"note","text":"--view","as":"decision"})
    );
    let text = "a".repeat(100_000);
    assert_eq!(
        steps
            .parse_step("note", std::slice::from_ref(&text))
            .unwrap(),
        json!({"verb":"note","text":text})
    );
}

#[test]
fn steps_schema_lists_verbs_with_loose_fields() {
    let table = builder().finish();
    let schema =
        &table.mcp_tools()[0]["inputSchema"]["properties"]["arguments"]["properties"]["steps"];
    assert_eq!(
        schema,
        &json!({"type":"array","items":{"type":"object","properties":{"verb":{"enum":["read","note","resume","number"]}},"required":["verb"]}})
    );
    assert_eq!(
        table.steps("rows", "steps").unwrap().verbs()[1].input_schema()["required"],
        json!(["text"])
    );
    checks::tools_generated(&table).unwrap();
}

#[test]
fn json_steps_validate_each_verb() {
    let table = builder().finish();
    for step in [
        json!({"verb":"note"}),
        json!({"verb":"read","as":"note"}),
        json!({"verb":"note","text":1}),
        json!({"verb":"read","view":"typo"}),
        json!({"verb":"unknown"}),
        json!({}),
        json!(null),
    ] {
        let call = json!({"operation":"rows","arguments":{"steps":[step]}});
        let failure = table
            .parse_mcp_call("example_read", call.clone())
            .unwrap_err();
        assert_eq!(failure.kind, FailureKind::BadRequest);
        assert!(failure.message.starts_with("steps[0]: "));
        assert_eq!(
            table.parse_http_call(call, &Author::Operator).unwrap_err(),
            failure
        );
    }
    let call = json!({"arguments":{"steps":[{"verb":"read","view":"dialogue"},{"verb":"note","text":"hello","as":"decision"}]}});
    assert_eq!(
        table
            .parse_mcp_call("example_read", call.clone())
            .unwrap()
            .arguments,
        call["arguments"]
    );
    assert_eq!(
        table
            .parse_mcp_call("example_read", json!({"arguments":{"steps":"read"}}))
            .unwrap_err()
            .message,
        "steps must be an array"
    );
    assert_eq!(
        table
            .parse_mcp_call("example_read", json!({"arguments":{"steps":[]}}))
            .unwrap()
            .arguments,
        json!({"steps":[]})
    );
}

#[test]
fn cli_and_http_query_validate_steps() {
    let table = builder().finish();
    for steps in [
        json!([{"verb":"note","text":"hello"}]),
        json!([{"verb":"read","text":"hello"}]),
    ] {
        let cli = table.parse_cli(&words(&["rows", "--steps", &steps.to_string()]), "request");
        let http =
            table.parse_http_query("rows", &[("steps".into(), steps.to_string())], "request");
        if steps[0]["verb"] == "note" {
            assert_eq!(cli.unwrap().request.arguments, json!({"steps":steps}));
            assert_eq!(http.unwrap().arguments, json!({"steps":steps}));
        } else {
            assert_eq!(
                cli.unwrap_err().message,
                "steps[0]: read: unknown argument text"
            );
            assert_eq!(
                http.unwrap_err().message,
                "steps[0]: read: unknown argument text"
            );
        }
    }
}

struct Count(Arc<AtomicUsize>);
impl Operation for Count {
    type Request = Rows;
    type Response = Value;
    fn execute(&self, _: Rows, _: RequestContext) -> OperationFuture<'_, Answer<Value>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Answer::ok(json!({"count":1})) })
    }
}

#[tokio::test]
async fn transports_refuse_invalid_steps_before_execution() {
    let count = Arc::new(AtomicUsize::new(0));
    let mut table = OperationTable::new(builder().finish());
    table.bind("rows", Count(count.clone())).unwrap();
    let invalid = json!({"operation":"rows","arguments":{"steps":[{"verb":"read","as":"decision"}]},"request_id":"r"});
    let request = http::Request::post("/v1/rows")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&invalid).unwrap())
        .unwrap();
    let response = table.http(request, CancellationToken::new()).await;
    assert_eq!(response.status(), 400);
    let answer: Answer<Value> = serde_json::from_slice(response.body()).unwrap();
    let Outcome::Error(failure) = answer.outcome else {
        panic!("expected a failure")
    };
    assert_eq!(failure.message, "steps[0]: read: unknown argument as");
    let mcp = crate::mcp(&table, "example_read", invalid.clone()).await;
    assert_eq!(mcp["isError"], true);
    let request: RunnableRequest = serde_json::from_value(invalid).unwrap();
    let answer = table
        .call_as(
            request,
            Via::Cli,
            Caller::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(answer.is_error());
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn step_declarations_refuse_ambiguous_words() {
    let mut steps = StepDeclarations::default();
    for form in [ArgumentForm::Words, ArgumentForm::Rest] {
        assert_eq!(
            steps
                .declare::<Note>(
                    "note",
                    command_surface::Access::Read,
                    vec![ArgumentSpec::new("text", form, "text")]
                )
                .unwrap_err()
                .message,
            "step positionals take one word; options belong to the step"
        );
    }
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Bad {
        verb: String,
    }
    assert_eq!(
        steps
            .declare::<Bad>("bad", command_surface::Access::Read, vec![])
            .unwrap_err()
            .message,
        "step fields use underscore names and reserve verb"
    );
    steps
        .declare::<Note>(
            "note",
            command_surface::Access::Read,
            vec![ArgumentSpec::new("text", ArgumentForm::Positional, "text")],
        )
        .unwrap();
    assert_eq!(
        steps
            .declare::<Note>("note", command_surface::Access::Read, vec![])
            .unwrap_err()
            .message,
        "step verb \"note\" is not a free name"
    );
    assert_eq!(
        steps
            .declare::<Note>("bad_name", command_surface::Access::Read, vec![])
            .unwrap_err()
            .message,
        "step verb \"bad_name\" is not a free name"
    );
}

#[test]
fn step_catalog_belongs_to_an_array_argument() {
    let mut builder = builder();
    assert_eq!(
        builder
            .declare_steps("rows", "selection", verbs())
            .unwrap_err()
            .message,
        "steps need an array argument and at least one verb"
    );
    assert_eq!(
        builder
            .declare_steps("rows", "missing", verbs())
            .unwrap_err()
            .message,
        "rows has no argument missing"
    );
    assert_eq!(
        builder
            .declare_steps("rows", "steps", verbs())
            .unwrap_err()
            .message,
        "rows.steps has step declarations already"
    );
}

#[test]
fn nullable_steps_preserve_null() {
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct OptionalRows {
        steps: Option<Vec<Value>>,
    }
    let mut builder = builder();
    builder
        .declare::<OptionalRows, Value>(
            OperationSpec::request(
                "optional",
                &["optional"],
                "read",
                "List rows",
                "Accept optional steps",
            ),
            |value, _| value.to_string(),
        )
        .unwrap();
    builder.declare_steps("optional", "steps", verbs()).unwrap();
    let table = builder.finish();
    for value in [Value::Null, json!([]), json!([{"verb":"read"}])] {
        let call = json!({"operation":"optional","arguments":{"steps":value}});
        assert_eq!(
            table
                .parse_mcp_call("example_read", call.clone())
                .unwrap()
                .arguments,
            call["arguments"]
        );
        assert_eq!(
            table
                .parse_http_call(call.clone(), &Author::Operator)
                .unwrap()
                .arguments,
            call["arguments"]
        );
    }
    let failure = table
        .parse_mcp_call(
            "example_read",
            json!({"operation":"optional","arguments":{"steps":false}}),
        )
        .unwrap_err();
    assert_eq!(failure.message, "steps must be an array");
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct LineRows {
    selection: Option<String>,
    #[serde(default)]
    references: Vec<String>,
    #[serde(default)]
    steps: Vec<Value>,
    #[serde(default)]
    all: bool,
}
fn line_table() -> Arc<OperationDeclarations> {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder.accept(RequestOption::Cursor);
    builder.accept(RequestOption::BudgetTokens);
    builder
        .declare::<LineRows, Value>(
            OperationSpec {
                kind: OperationKind::Request { tool: None },
                arguments: vec![ArgumentSpec::new(
                    "all",
                    ArgumentForm::Flag,
                    "Every matched row",
                )],
                ..OperationSpec::request("rows", &["rows"], "", "A line", "Selected rows and verbs")
            },
            |value, _| value.to_string(),
        )
        .unwrap();
    builder
        .declare_steps(
            "rows",
            "steps",
            verbs().cli_selection("selection", "references"),
        )
        .unwrap();
    builder.finish()
}
#[test]
fn line_commands_keep_step_options_and_request_options_distinct() {
    let table = line_table();
    let request = RunnableRequest {
        operation: "rows".into(),
        arguments: json!({"selection":"session:example:one", "steps":[{"verb":"read","view":"dialogue","show":["text","tool"],"include_tools":false},{"verb":"note","text":"Reader's notes", "as":"decision"}],"all":true}),
        request_id: "page ' identity".into(),
        deadline: Deadline::Milliseconds(500),
        budget_tokens: TokenBudget::Tokens(200),
        cursor: Some("opaque-next".into()),
        fresh: true,
        format: Format::Json,
    };
    assert_eq!(
        table.cli_command(&request).unwrap(),
        "example --all --request-id 'page '\\'' identity' --deadline 500 --budget 200 --cursor opaque-next --fresh --json -- session:example:one read --view dialogue --show text --show tool note 'Reader'\\''s notes' --as decision"
    );
}
#[test]
fn line_commands_name_reference_sets_through_standard_input() {
    let table = line_table();
    let request = RunnableRequest {
        operation: "rows".into(),
        arguments: json!({"references":["session:example:one", "session:example:two'quoted"],"steps":[{"verb":"note","text":"hello"}]}),
        request_id: "named".into(),
        deadline: Deadline::None,
        budget_tokens: TokenBudget::Unlimited,
        cursor: None,
        fresh: false,
        format: Format::default(),
    };
    assert_eq!(
        table.cli_command(&request).unwrap(),
        "printf '%s\\n' session:example:one 'session:example:two'\\''quoted' | example --request-id named --deadline none --budget none - note hello"
    );
    assert_eq!(
        table
            .cli_command_with(&request, &["--archive", "/a b"])
            .unwrap(),
        "printf '%s\\n' session:example:one 'session:example:two'\\''quoted' | example --archive '/a b' --request-id named --deadline none --budget none - note hello"
    );
}
#[test]
fn line_commands_refuse_unrepresentable_fields() {
    let table = line_table();
    let request = RunnableRequest {
        operation: "rows".into(),
        arguments: json!({"selection":"sessions","mystery":1}),
        request_id: "invalid".into(),
        deadline: Deadline::Default,
        budget_tokens: TokenBudget::Default,
        cursor: None,
        fresh: false,
        format: Format::default(),
    };
    assert_eq!(
        table.cli_command(&request).unwrap_err().message,
        "the line's options cannot be written as command-line arguments"
    );
}
#[test]
fn line_commands_force_option_words_but_not_required_verb_words() {
    let table = line_table();
    for (text, expected) in [
        ("read", "example --request-id literal -- sessions note read"),
        (
            "--hidden",
            "example --request-id literal -- sessions note -- --hidden",
        ),
    ] {
        let request = RunnableRequest {
            operation: "rows".into(),
            arguments: json!({"selection":"sessions","steps":[{"verb":"note","text":text}]}),
            request_id: "literal".into(),
            deadline: Deadline::Default,
            budget_tokens: TokenBudget::Default,
            cursor: None,
            fresh: false,
            format: Format::default(),
        };
        assert_eq!(table.cli_command(&request).unwrap(), expected);
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct DeclaredNullLimit {
    #[serde(default)]
    #[schemars(extend("cli_null" = "none"))]
    limit: Option<u64>,
    cursor: Option<String>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct PlainNullLimit {
    limit: Option<u64>,
}
fn null_limit_steps() -> StepDeclarations {
    let mut steps = StepDeclarations::default();
    steps
        .declare::<DeclaredNullLimit>(
            "read",
            command_surface::Access::Read,
            vec![
                ArgumentSpec::new("limit", ArgumentForm::Named, "A count or none"),
                ArgumentSpec::new("cursor", ArgumentForm::Named, "The next page"),
            ],
        )
        .unwrap();
    steps
        .declare::<PlainNullLimit>(
            "plain",
            command_surface::Access::Read,
            vec![ArgumentSpec::new("limit", ArgumentForm::Named, "A count")],
        )
        .unwrap();
    steps
}

#[test]
fn http_step_uses_the_selected_verb_without_a_request_envelope() {
    let fields = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<Vec<_>>()
    };
    let steps = verbs();
    let read = fields(&[
        ("show", "one,two"),
        ("show", "three"),
        ("include_tools", ""),
        ("view", "dialogue"),
    ]);
    assert_eq!(
        steps.parse_http_step("read", &read).unwrap(),
        json!({"verb":"read", "view":"dialogue", "show":["one,two", "three"], "include_tools":true})
    );
    assert!(steps.parse_http_step("missing", &[]).is_err());
    assert!(steps.parse_http_step("number", &[]).is_err());
    for invalid in [
        fields(&[("view", "invalid")]),
        fields(&[("view", "dialogue"), ("view", "transcript")]),
        fields(&[("verb", "note")]),
        fields(&[("operation", "note")]),
        fields(&[("request_id", "replacement")]),
        fields(&[("arguments", "{}")]),
    ] {
        assert!(
            steps.parse_http_step("read", &invalid).is_err(),
            "{invalid:?}"
        );
    }
    let limits = null_limit_steps();
    assert_eq!(
        limits.parse_http_step("read", &[]).unwrap(),
        json!({"verb":"read"})
    );
    for (word, expected) in [("none", Value::Null), ("0", json!(0))] {
        let pairs = fields(&[("cursor", "page + 1"), ("limit", word)]);
        assert_eq!(
            limits.parse_http_step("read", &pairs).unwrap(),
            json!({"verb":"read", "cursor":"page + 1", "limit":expected})
        );
    }
    assert!(
        limits
            .parse_http_step("plain", &fields(&[("limit", "none")]))
            .is_err()
    );
}

#[test]
fn declared_null_word_preserves_explicit_null_numbers_and_absence() {
    let steps = null_limit_steps();
    assert_eq!(
        steps
            .parse_step("read", &words(&["--limit", "none"]))
            .unwrap(),
        json!({"verb":"read","limit":null})
    );
    assert_eq!(
        steps.parse_step("read", &[]).unwrap(),
        json!({"verb":"read"})
    );
    for n in [0, 1, u64::MAX] {
        assert_eq!(
            steps
                .parse_step("read", &words(&["--limit", &n.to_string()]))
                .unwrap(),
            json!({"verb":"read","limit":n})
        );
    }
    assert!(
        steps
            .parse_step("plain", &words(&["--limit", "none"]))
            .is_err()
    );
    assert!(
        steps
            .parse_step("read", &words(&["--limit", "unlimited"]))
            .is_err()
    );
    assert!(
        steps
            .parse_step("read", &words(&["--limit", "-1"]))
            .is_err()
    );
    let input = words(&[
        "read",
        "--limit",
        "none",
        "--cursor",
        "page cursor",
        "plain",
        "--limit",
        "3",
    ]);
    let first = steps
        .split_step(&input, 0, |_, _, _| {
            Ok::<_, std::convert::Infallible>(false)
        })
        .unwrap();
    assert_eq!(
        first.step,
        json!({"verb":"read","limit":null,"cursor":"page cursor"})
    );
    assert_eq!(first.end, 5);
    let second = steps
        .split_step(&input, first.end, |_, _, _| {
            Ok::<_, std::convert::Infallible>(false)
        })
        .unwrap();
    assert_eq!(second.step, json!({"verb":"plain","limit":3}));
    assert_eq!(second.end, input.len());
}

#[test]
fn declared_null_word_is_retained_in_ready_line_rendering() {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder.accept(RequestOption::Cursor);
    builder.accept(RequestOption::BudgetTokens);
    builder
        .declare::<LineRows, Value>(
            OperationSpec {
                kind: OperationKind::Request { tool: None },
                arguments: vec![ArgumentSpec::new(
                    "all",
                    ArgumentForm::Flag,
                    "Every selected row",
                )],
                ..OperationSpec::request("rows", &["rows"], "", "A line", "Selected rows")
            },
            |value, _| value.to_string(),
        )
        .unwrap();
    builder
        .declare_steps(
            "rows",
            "steps",
            null_limit_steps().cli_selection("selection", "references"),
        )
        .unwrap();
    let table = builder.finish();
    let request = RunnableRequest {
        operation: "rows".into(),
        arguments: json!({"selection":"session:example:one","steps":[{"verb":"read","limit":null,"cursor":"page cursor"},{"verb":"plain","limit":3}],"all":true}),
        request_id: "budget identity".into(),
        deadline: Deadline::Milliseconds(500),
        budget_tokens: TokenBudget::Tokens(73),
        cursor: Some("outer cursor".into()),
        fresh: true,
        format: Format::Json,
    };
    assert_eq!(
        table.cli_command(&request).unwrap(),
        "example --all --request-id 'budget identity' --deadline 500 --budget 73 --cursor 'outer cursor' --fresh --json -- session:example:one read --cursor 'page cursor' --limit none plain --limit 3"
    );
    let mut omitted = request;
    omitted.arguments["steps"][0]
        .as_object_mut()
        .unwrap()
        .remove("limit");
    assert_eq!(
        table.cli_command(&omitted).unwrap(),
        "example --all --request-id 'budget identity' --deadline 500 --budget 73 --cursor 'outer cursor' --fresh --json -- session:example:one read --cursor 'page cursor' plain --limit 3"
    );
}

#[test]
fn null_spelling_can_belong_to_a_referenced_type_and_requires_nullable_json() {
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(untagged)]
    #[schemars(extend("cli_null" = "none"))]
    enum Limit {
        Number(u64),
        Unlimited,
    }
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Referenced {
        limit: Limit,
    }
    let mut steps = StepDeclarations::default();
    steps
        .declare::<Referenced>(
            "typed",
            command_surface::Access::Read,
            vec![ArgumentSpec::new("limit", ArgumentForm::Named, "A limit")],
        )
        .unwrap();
    assert_eq!(
        steps
            .parse_step("typed", &words(&["--limit", "none"]))
            .unwrap(),
        json!({"verb":"typed","limit":null})
    );
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Invalid {
        #[schemars(extend("cli_null" = "none"))]
        limit: u64,
    }
    assert_eq!(
        steps
            .declare::<Invalid>(
                "invalid",
                command_surface::Access::Read,
                vec![ArgumentSpec::new("limit", ArgumentForm::Named, "A count")]
            )
            .unwrap_err()
            .message,
        "invalid: limit: cli_null needs a plain word on a nullable JSON argument"
    );
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(untagged)]
    enum Scalar {
        Count(u64),
        Flag(bool),
        Empty,
    }
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct FieldSpelling {
        #[schemars(extend("cli_null" = "none"))]
        limit: Scalar,
    }
    steps
        .declare::<FieldSpelling>(
            "field",
            command_surface::Access::Read,
            vec![ArgumentSpec::new("limit", ArgumentForm::Named, "A scalar")],
        )
        .unwrap();
    assert_eq!(
        steps
            .parse_step("field", &words(&["--limit", "none"]))
            .unwrap(),
        json!({"verb":"field","limit":null})
    );
    assert_eq!(
        steps
            .parse_step("field", &words(&["--limit", "true"]))
            .unwrap(),
        json!({"verb":"field","limit":true})
    );
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct ConflictingLiteral {
        #[schemars(extend("cli_null" = "true"))]
        limit: Scalar,
    }
    assert!(
        steps
            .declare::<ConflictingLiteral>(
                "conflicting",
                command_surface::Access::Read,
                vec![ArgumentSpec::new("limit", ArgumentForm::Named, "A scalar")]
            )
            .is_err()
    );
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct InvalidWord {
        #[schemars(extend("cli_null" = "two words"))]
        limit: Option<u64>,
    }
    assert!(
        steps
            .declare::<InvalidWord>(
                "invalid-word",
                command_surface::Access::Read,
                vec![ArgumentSpec::new("limit", ArgumentForm::Named, "A count")]
            )
            .is_err()
    );
}

#[test]
fn double_dash_ends_option_parsing_when_splitting_as_when_parsing() {
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Pair {
        first: String,
        second: Option<String>,
        #[serde(default)]
        loud: bool,
    }
    let mut steps = StepDeclarations::default();
    steps
        .declare::<Pair>(
            "pair",
            Access::Read,
            vec![
                ArgumentSpec::new("first", ArgumentForm::Positional, "first"),
                ArgumentSpec::new("second", ArgumentForm::Positional, "second"),
                ArgumentSpec::new("loud", ArgumentForm::Flag, "loud"),
            ],
        )
        .unwrap();
    let split = |line: &[&str]| {
        steps
            .split_step(&words(line), 0, |_, _, _| {
                Ok::<_, std::convert::Infallible>(false)
            })
            .unwrap()
    };
    for (line, end, expected) in [
        (
            &["pair", "--", "a", "--loud", "pair"][..],
            4,
            json!({"verb":"pair","first":"a","second":"--loud"}),
        ),
        (
            &["pair", "--", "--loud", "pair", "pair"][..],
            4,
            json!({"verb":"pair","first":"--loud","second":"pair"}),
        ),
        (
            &["pair", "--loud", "--", "a"][..],
            4,
            json!({"verb":"pair","first":"a","loud":true}),
        ),
    ] {
        let split = split(line);
        assert_eq!(split.end, end, "{line:?}");
        assert_eq!(split.step, expected, "{line:?}");
        assert!(split.argument_words.iter().all(|word| word.literal));
        // The words the split consumed parse to the same step.
        assert_eq!(
            steps
                .parse_step("pair", &words(&line[1..split.end]))
                .unwrap(),
            expected
        );
    }
}

#[test]
fn printed_steps_keep_each_steps_positionals_apart() {
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Field {
        name: String,
        instruction: Option<String>,
        #[serde(default)]
        loud: bool,
    }
    let declarations = || {
        let mut steps = StepDeclarations::default();
        steps
            .declare::<Field>(
                "field",
                Access::Read,
                vec![
                    ArgumentSpec::new("name", ArgumentForm::Positional, "name"),
                    ArgumentSpec::new("instruction", ArgumentForm::Positional, "instruction"),
                    ArgumentSpec::new("loud", ArgumentForm::Flag, "loud"),
                ],
            )
            .unwrap();
        steps
    };
    let mut builder = builder();
    builder
        .declare::<LineRows, Value>(
            OperationSpec {
                kind: OperationKind::Request { tool: None },
                ..OperationSpec::request("lines", &["lines"], "", "A line", "Rows and verbs")
            },
            |value, _| value.to_string(),
        )
        .unwrap();
    builder
        .declare_steps(
            "lines",
            "steps",
            declarations().cli_selection("selection", "references"),
        )
        .unwrap();
    let table = builder.finish();
    let print = |steps: &[Value]| {
        table.cli_command(&RunnableRequest {
            operation: "lines".into(),
            arguments: json!({"selection":"sessions","steps":steps}),
            request_id: "r".into(),
            deadline: Deadline::Default,
            budget_tokens: TokenBudget::Default,
            cursor: None,
            fresh: false,
            format: Format::default(),
        })
    };
    let prefix = "example --request-id r -- sessions ";
    // Every pair of steps over plain, verb and option words is either
    // printed as a line that splits into the same steps, or refused because
    // a literal name without its instruction would take the next verb.
    let mut steps = vec![];
    for name in ["plain", "field", "--loud", "-"] {
        for instruction in [None, Some("plain"), Some("field"), Some("--"), Some("-x")] {
            for loud in [false, true] {
                let mut step = json!({"verb":"field","name":name});
                if let Some(instruction) = instruction {
                    step["instruction"] = instruction.into();
                }
                if loud {
                    step["loud"] = true.into();
                }
                steps.push(step);
            }
        }
    }
    for first in &steps {
        for second in &steps {
            let pair = [first.clone(), second.clone()];
            let unwritable =
                first["name"].as_str().unwrap().starts_with('-') && first["instruction"].is_null();
            let printed = print(&pair);
            if unwritable {
                assert_eq!(
                    printed.unwrap_err().message,
                    "field needs instruction before another step on the command line",
                    "{pair:?}"
                );
                continue;
            }
            let line = printed.unwrap();
            let args = words(
                &line
                    .strip_prefix(prefix)
                    .unwrap()
                    .split(' ')
                    .collect::<Vec<_>>(),
            );
            let mut start = 0;
            for expected in &pair {
                let split = declarations()
                    .split_step(&args, start, |_, _, _| {
                        Ok::<_, std::convert::Infallible>(false)
                    })
                    .unwrap();
                assert_eq!(&split.step, expected, "{line}");
                start = split.end;
            }
            assert_eq!(start, args.len(), "{line}");
        }
    }
    // Nothing follows the last step, so its literal name needs no instruction.
    assert_eq!(
        print(&[json!({"verb":"field","name":"--loud"})]).unwrap(),
        format!("{prefix}field -- --loud")
    );
}
