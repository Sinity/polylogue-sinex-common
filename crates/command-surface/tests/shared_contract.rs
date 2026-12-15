//! The pieces both products' front ends share: the failure line, the MCP
//! result, step reports, line options, proxy-derived request identity and
//! the generated argument and tool declarations.
use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Mutex};

#[test]
fn the_failure_line_skips_a_code_that_repeats_its_kind() {
    let repeated =
        Failure::new(FailureKind::InvalidQuery, "no such field").with_code("invalid_query");
    assert_eq!(
        failure_line("error", &repeated),
        "error (invalid_query): no such field\n"
    );
    let product = Failure::new(FailureKind::NotFound, "gone").with_code("stale_cursor");
    assert_eq!(
        failure_line("sinexctl", &product),
        "sinexctl (not_found: stale_cursor): gone\n"
    );
    let plain = Failure::new(FailureKind::BadRequest, "bell \u{7}");
    assert_eq!(
        failure_line("polylogue", &plain),
        "polylogue (bad_request): bell \\x07\n"
    );
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Line {
    /// One query or reference
    selection: Option<String>,
    #[serde(default)]
    references: Vec<String>,
    #[serde(default)]
    steps: Vec<Value>,
    /// Every matched row
    #[serde(default)]
    all: bool,
    #[serde(default)]
    dry_run: bool,
}

/// `note TEXT`: Attach a note to each row. It is kept with its author.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Note {
    text: String,
}
/// `read`: Read each row.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Read {
    #[serde(default)]
    around: Option<u32>,
}

fn verbs() -> StepDeclarations {
    let mut steps = StepDeclarations::default()
        .cli_selection("selection", "references")
        .line_options(&[LineOption::All, LineOption::DryRun]);
    steps
        .declare::<Read>(
            "read",
            Access::Read,
            vec![ArgumentSpec::new(
                "around",
                ArgumentForm::Named,
                "context rows",
            )],
        )
        .unwrap();
    steps
        .declare::<Note>(
            "note",
            Access::Write,
            vec![ArgumentSpec::new(
                "text",
                ArgumentForm::Positional,
                "the note",
            )],
        )
        .unwrap();
    steps
}

fn line_declarations() -> DeclarationsBuilder {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    for (name, access) in [("read", Access::Read), ("write", Access::Write)] {
        builder
            .declare_tool(ToolFamily {
                name: name.into(),
                access,
                description: "replaced by the generated description".into(),
                open_world: false,
                idempotent: true,
                destructive: true,
            })
            .unwrap();
    }
    builder
        .declare::<Line, Value>(
            OperationSpec::request("rows", &["rows"], "read", "Rows and steps", "A line"),
            |value, _| format!("rows: {value}\n"),
        )
        .unwrap();
    builder.declare_steps("rows", "steps", verbs()).unwrap();
    builder
}

#[test]
fn line_options_are_declared_once_for_the_request() {
    let declarations = line_declarations().finish();
    let spec = declarations.spec_named("rows").unwrap();
    assert_eq!(spec.argument("all").unwrap().form, ArgumentForm::Flag);
    assert_eq!(spec.argument("dry_run").unwrap().form, ArgumentForm::Flag);
    let request = RunnableRequest {
        operation: "rows".into(),
        arguments: json!({"selection": "topic", "steps": [{"verb": "note", "text": "kept"}], "all": true, "dry_run": true}),
        request_id: "id".into(),
        deadline: Deadline::Default,
        budget_tokens: TokenBudget::Default,
        cursor: None,
        fresh: false,
        format: Format::default(),
    };
    let arguments = &request.arguments;
    assert!(declarations.line_option("rows", LineOption::All, arguments));
    assert!(declarations.line_option("rows", LineOption::DryRun, arguments));
    assert!(!declarations.line_option("rows", LineOption::All, &json!({})));
    assert_eq!(
        declarations.cli_command(&request).unwrap(),
        "example --dry-run --all --request-id id -- topic note kept"
    );
}

#[test]
fn a_line_option_needs_a_boolean_field() {
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Bare {
        selection: Option<String>,
        #[serde(default)]
        references: Vec<String>,
        #[serde(default)]
        steps: Vec<Value>,
    }
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare::<Bare, Value>(
            OperationSpec {
                kind: OperationKind::Request { tool: None },
                ..OperationSpec::request("rows", &["rows"], "", "Rows", "A line")
            },
            |value, _| value.to_string(),
        )
        .unwrap();
    assert!(builder.declare_steps("rows", "steps", verbs()).is_err());
}

#[test]
fn tool_descriptions_are_generated_from_the_declarations() {
    let mut builder = line_declarations();
    let text = ToolText {
        opening: "Read rows. Steps:".into(),
        closing: "dry_run says what each step would do.".into(),
        example: r#"{"arguments":{"selection":"topic"}}"#.into(),
    };
    builder.describe_tool("read", &text).unwrap();
    builder
        .describe_tool(
            "write",
            &ToolText {
                opening: "Everything read does, plus notes. Steps add:".into(),
                ..ToolText::default()
            },
        )
        .unwrap();
    let declarations = builder.finish();
    let tools = declarations.mcp_tools();
    assert_eq!(
        tools[0]["description"],
        "Read rows. Steps:\n  read(around?) Read each row.\nOperations: rows(selection?, references?, steps?, all?, dry_run?)\ndry_run says what each step would do.\nExample: {\"arguments\":{\"selection\":\"topic\"}}"
    );
    assert_eq!(
        tools[1]["description"],
        "Everything read does, plus notes. Steps add:\n  note(text) Attach a note to each row."
    );
    assert!(declarations.tool_description("absent", &text).is_err());
}

#[test]
fn arguments_come_from_a_request_types_doc_comments() {
    /// A synthetic request.
    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Request {
        /// What to find
        #[schemars(extend("argument_form" = "positional"))]
        query: String,
        /// Tags to keep
        #[serde(default)]
        tag: Vec<String>,
        /// Include hidden rows
        #[serde(default)]
        hidden: bool,
        /// Rows per page
        limit: Option<u32>,
        /// Internal knob
        #[schemars(extend("unlisted" = true))]
        #[serde(default)]
        knob: Option<String>,
    }
    let arguments =
        arguments_from_schema(&schemars::schema_for!(Request).to_value(), false).unwrap();
    let mut tag = ArgumentSpec::new("tag", ArgumentForm::Repeated, "Tags to keep");
    tag.value_delimiter = Some(',');
    assert_eq!(
        arguments,
        vec![
            ArgumentSpec::new("query", ArgumentForm::Positional, "What to find"),
            tag,
            ArgumentSpec::new("hidden", ArgumentForm::Flag, "Include hidden rows"),
            ArgumentSpec::new("limit", ArgumentForm::Named, "Rows per page"),
            ArgumentSpec::new("knob", ArgumentForm::Named, "Internal knob").unlisted(),
        ]
    );
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare::<Request, Value>(
            OperationSpec {
                arguments,
                kind: OperationKind::Request { tool: None },
                ..OperationSpec::request("find", &["find"], "", "Find", "Find rows")
            },
            |value, _| value.to_string(),
        )
        .unwrap();
    let declarations = builder.finish();
    let parsed = declarations
        .parse_cli(
            &["find", "--tag", "a,b", "--tag", "c", "topic"].map(String::from),
            "id",
        )
        .unwrap();
    assert_eq!(
        parsed.request.arguments,
        json!({"query": "topic", "tag": ["a", "b", "c"]})
    );
    let bad = json!({"properties": {"x": {"type": "string", "argument_form": "sideways"}}});
    assert!(arguments_from_schema(&bad, false).is_err());
}

#[test]
fn step_reports_round_trip_and_decide_the_outcome() {
    let done = StepReport {
        verb: "note".into(),
        request_id: Some("line:0".into()),
        outcome: StepOutcome::Done {
            reply: json!({"noted": 1}),
            undo: vec!["example rows -- note:1 delete".into()],
        },
    };
    let failed = StepReport {
        verb: "tag".into(),
        request_id: Some("line:1".into()),
        outcome: StepOutcome::<Value>::Failed {
            error: Failure::new(FailureKind::Conflict, "changed"),
        },
    };
    let rest = StepReport::<Value>::not_run("read");
    let wire = serde_json::to_value([&done, &failed, &rest]).unwrap();
    assert_eq!(
        wire,
        json!([
            {"verb":"note","request_id":"line:0","outcome":{"status":"done","reply":{"noted":1},"undo":["example rows -- note:1 delete"]}},
            {"verb":"tag","request_id":"line:1","outcome":{"status":"failed","error":serde_json::to_value(Failure::new(FailureKind::Conflict, "changed")).unwrap()}},
            {"verb":"read","outcome":{"status":"not_run"}}
        ])
    );
    let back: Vec<StepReport<Value>> = serde_json::from_value(wire).unwrap();
    assert_eq!(back, vec![done.clone(), failed.clone(), rest.clone()]);

    // After a committed step the failure travels with what completed.
    let reports = vec![done.clone(), failed.clone(), rest.clone()];
    assert!(matches!(
        steps_outcome(&reports, Outcome::Ok(()), None, "value"),
        Outcome::ErrorAfter { value: "value", ref error } if error.message == "changed"
    ));
    // Nothing took effect: a plain error.
    let first = vec![failed.clone(), rest];
    assert!(matches!(
        steps_outcome(&first, Outcome::Ok(()), None, ()),
        Outcome::Error(_)
    ));
    // A step that stopped early kept part of its effects.
    let partial = vec![StepReport {
        verb: "archive".into(),
        request_id: None,
        outcome: StepOutcome::StoppedEarly {
            error: Failure::new(FailureKind::StoppedEarly, "writer stopped"),
            reply: json!({"archived": 2}),
            undo: vec![],
        },
    }];
    assert!(matches!(
        steps_outcome(&partial, Outcome::Ok(()), None, ()),
        Outcome::ErrorAfter { .. }
    ));
    // A dry run's refusal is not a failure.
    let dry = vec![StepReport {
        verb: "note".into(),
        request_id: None,
        outcome: StepOutcome::<Value>::WouldDo {
            would: "note 3 rows".into(),
            refusal: Some(Failure::new(FailureKind::Refused, "needs all")),
        },
    }];
    assert!(matches!(
        steps_outcome(&dry, Outcome::Ok(()), None, ()),
        Outcome::Ok(())
    ));
    // Completed steps keep what they merged to.
    let done_only = vec![done.clone()];
    assert_eq!(
        steps_outcome(
            &done_only,
            Outcome::Degraded {
                value: (),
                missing: vec!["index".into()]
            },
            None,
            1
        ),
        Outcome::Degraded {
            value: 1,
            missing: vec!["index".into()]
        }
    );
    assert_eq!(
        steps_outcome::<Value, _>(&[], Outcome::Empty(()), None, 1),
        Outcome::Empty(1)
    );
    // A failure of the line after every step was done keeps their effects.
    let delivery = Failure::new(FailureKind::Io, "report not delivered");
    assert_eq!(
        steps_outcome(&done_only, Outcome::Ok(()), Some(delivery.clone()), 1),
        Outcome::ErrorAfter {
            value: 1,
            error: delivery.clone()
        }
    );
    let read_only = vec![StepReport::<Value>::not_run("read")];
    assert_eq!(
        steps_outcome(&read_only, Outcome::Ok(()), Some(delivery.clone()), 1),
        Outcome::Error(delivery)
    );
    assert_eq!(steps_failure(&[done, failed]).unwrap().message, "changed");
}

struct Remember(Mutex<BTreeMap<String, usize>>);
impl Operation for Remember {
    type Request = Line;
    type Response = Value;
    fn execute(&self, _: Line, context: RequestContext) -> OperationFuture<'_, Answer<Value>> {
        Box::pin(async move {
            let mut runs = self.0.lock().unwrap();
            let next = runs.len() + 1;
            let run = *runs.entry(context.request_id.clone()).or_insert(next);
            Answer::ok(json!({"run": run, "rows": ["a", "b"]}))
        })
    }
}

fn mcp_caller(author: &str) -> Caller {
    Caller::default().with_authorship(Authorship {
        author: Author::parse(author).unwrap(),
        via: Via::Mcp,
    })
}

#[tokio::test]
async fn a_proxy_derived_id_is_scoped_by_the_computed_author() {
    let declarations = line_declarations().finish();
    let mut table = OperationTable::new(declarations.clone());
    table.bind("rows", Remember(Mutex::default())).unwrap();
    let call = json!({"arguments": {"selection": "topic"}});
    let proxied = declarations
        .parse_mcp_proxy_call("example_read", call.clone())
        .unwrap();
    assert!(proxied.request_id.starts_with(DERIVED_REQUEST));
    let explicit = declarations
        .parse_mcp_proxy_call(
            "example_read",
            json!({"arguments": {"selection": "topic"}, "request_id": "mine"}),
        )
        .unwrap();
    assert_eq!(explicit.request_id, "mine");
    // A follow-up repeats a marked ID; it is still the caller's own.
    let repeated = declarations
        .parse_mcp_proxy_call(
            "example_read",
            json!({"arguments": {"selection": "topic"}, "request_id": proxied.request_id.clone()}),
        )
        .unwrap();
    assert_eq!(repeated.request_id, proxied.request_id);

    let run = |caller: Caller| {
        let table = &table;
        let request = proxied.clone();
        async move {
            table
                .call_as(request, Via::Cli, caller, CancellationToken::new())
                .await
                .value()
                .unwrap()["run"]
                .clone()
        }
    };
    let one = run(mcp_caller("agent:codex:one")).await;
    assert_eq!(run(mcp_caller("agent:codex:one")).await, one);
    assert_ne!(run(mcp_caller("agent:codex:two")).await, one);
    // Only an MCP caller's derived ID is rewritten.
    let scoped = proxied.clone().scoped_to(&mcp_caller("agent:codex:one"));
    // The bytes Polylogue's daemon hashed: author, NUL, derived ID.
    let pinned = RunnableRequest {
        request_id: format!("{DERIVED_REQUEST}same-call"),
        ..proxied.clone()
    }
    .scoped_to(&mcp_caller("agent:codex:one"));
    assert_eq!(
        pinned.request_id,
        "32e7cb0b0fbb9d57df8e46e29ca4d4e3cb898999f99f06165173528946ab5278"
    );
    assert_eq!(scoped.request_id.len(), 64);
    assert_eq!(proxied.clone().scoped_to(&Caller::default()), proxied);
    assert_eq!(
        explicit.clone().scoped_to(&mcp_caller("agent:codex:one")),
        explicit
    );
}

#[test]
fn a_value_its_renderer_refuses_is_an_mcp_error() {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare_tool(ToolFamily {
            name: "read".into(),
            access: Access::Read,
            description: "replaced by the generated description".into(),
            open_world: false,
            idempotent: true,
            destructive: false,
        })
        .unwrap();
    builder
        .declare::<Line, Vec<String>>(
            OperationSpec::request("rows", &["rows"], "read", "Rows", "A line"),
            |rows, _| format!("rows: {}\n", rows.join(",")),
        )
        .unwrap();
    let declarations = builder.finish();
    let request = declarations
        .parse_mcp_call("example_read", json!({"arguments": {"selection": "topic"}}))
        .unwrap();
    let result = declarations.mcp_result(Some(&request), Answer::ok(json!({"not": "rows"})));
    assert_eq!(result["isError"], true);
}

#[test]
fn the_mcp_result_sends_rendered_rows_once() {
    let declarations = line_declarations().finish();
    let request = declarations
        .parse_mcp_call("example_read", json!({"arguments": {"selection": "topic"}}))
        .unwrap();
    let result = declarations.mcp_result(Some(&request), Answer::ok(json!(["a", "b"])));
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("rows: [\"a\",\"b\"]\n"), "{text}");
    assert_eq!(result["isError"], false);
    assert!(result.get("structuredContent").is_none(), "{result}");

    let mut json_request = request.clone();
    json_request.format = Format::Json;
    let result = declarations.mcp_result(Some(&json_request), Answer::ok(json!(["a"])));
    let structured = &result["structuredContent"];
    assert_eq!(structured["value"], json!(["a"]));
    assert_eq!(
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
        *structured
    );
    // What completed before a failure is rendered once, in the text part.
    let after = declarations.mcp_result(
        Some(&request),
        Answer {
            outcome: Outcome::ErrorAfter {
                value: json!(["a"]),
                error: Failure::new(FailureKind::Conflict, "changed"),
            },
            envelope: Envelope::default(),
        },
    );
    let text = after["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("rows: [\"a\"]\nerror (conflict): changed\n"),
        "{text}"
    );
    assert!(after.get("structuredContent").is_none());
    assert_eq!(after["isError"], true);
    let failed = declarations.mcp_result(
        None,
        Answer::error(Failure::new(FailureKind::BadRequest, "no").with_code("bad_request")),
    );
    assert_eq!(failed["isError"], true);
    assert!(
        failed["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("error (bad_request): no\n")
    );
    // A call refused before it parsed answers in the format it asked for.
    let refused = declarations.mcp_refusal(
        &json!({"format": "json"}),
        Failure::new(FailureKind::BadRequest, "no"),
    );
    assert_eq!(refused["isError"], true);
    assert_eq!(refused["structuredContent"]["error"]["kind"], "bad_request");
    let refused = declarations.mcp_refusal(&json!({}), Failure::new(FailureKind::BadRequest, "no"));
    assert!(refused.get("structuredContent").is_none(), "{refused}");
    assert!(
        refused["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("error (bad_request): no\n")
    );
}
