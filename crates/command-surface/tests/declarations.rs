use crate::checks;
use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    text: String,
}

fn declarations() -> Arc<OperationDeclarations> {
    let mut deadlines = Deadlines::default();
    deadlines.set(LatencyClass::Read, Some(Duration::from_secs(2)));
    let mut declarations = OperationDeclarations::builder("example", deadlines);
    declarations
        .declare_tool(ToolFamily {
            name: "query".into(),
            access: command_surface::Access::Read,
            description: "Read synthetic text".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    declarations
        .declare::<Input, String>(
            OperationSpec::request(
                "read",
                &["read"],
                "query",
                "Read text",
                "Read the requested synthetic value",
            ),
            |answer, _style| format!("{answer}\n"),
        )
        .unwrap();
    declarations.finish()
}

#[test]
fn declarations_parse_describe_and_render_without_runtime_handlers() {
    let declarations = declarations();
    let parsed = declarations
        .parse_cli(&["read".into(), "--text".into(), "hello".into()], "request")
        .unwrap();
    assert_eq!(parsed.request.arguments, json!({"text": "hello"}));
    assert_eq!(declarations.complete("re"), vec!["read"]);
    assert!(declarations.help_for("read").unwrap().contains("Read text"));
    assert_eq!(declarations.mcp_tools()[0]["name"], "example_query");
    assert_eq!(
        declarations.deadline(&parsed.request),
        Some(Duration::from_secs(2))
    );
    assert_eq!(
        declarations
            .render_text("read", &Answer::ok(json!("hello")), TextStyle::Plain)
            .unwrap(),
        "hello\n"
    );
    checks::tools_generated(&declarations).unwrap();
}

struct Read;
impl Operation for Read {
    type Request = Input;
    type Response = String;
    fn execute(&self, request: Input, _: RequestContext) -> OperationFuture<'_, Answer<String>> {
        Box::pin(async move { Answer::ok(request.text) })
    }
}
struct WrongInput;
impl Operation for WrongInput {
    type Request = Value;
    type Response = String;
    fn execute(&self, _: Value, _: RequestContext) -> OperationFuture<'_, Answer<String>> {
        Box::pin(async { Answer::ok(String::new()) })
    }
}

/// Completes its text, then fails: a line whose later step failed.
struct Stopped;
impl Operation for Stopped {
    type Request = Input;
    type Response = String;
    fn execute(&self, request: Input, _: RequestContext) -> OperationFuture<'_, Answer<String>> {
        Box::pin(async move {
            Answer::error_after(
                request.text,
                Failure::new(FailureKind::Conflict, "the next step lost a race"),
            )
        })
    }
}

#[tokio::test]
async fn an_error_after_completed_work_is_dispatched_and_rendered_with_its_value() {
    let declarations = declarations();
    let mut table = OperationTable::new(declarations.clone());
    table.bind("read", Stopped).unwrap();
    let request = RunnableRequest::new("read", json!({"text": "tagged"}), "r-1");
    let answer = table
        .call_as(
            request.clone(),
            Via::Cli,
            Caller::default(),
            Default::default(),
        )
        .await;
    assert_eq!(
        answer.outcome,
        Outcome::ErrorAfter {
            value: json!("tagged"),
            error: Failure::new(FailureKind::Conflict, "the next step lost a race"),
        }
    );
    assert_eq!(answer.exit_code(), FailureKind::Conflict.exit_code());
    // Text prints what completed, then the failure.
    let text =
        declarations.render_answer(Via::Cli, Some(&request), answer.clone(), TextStyle::Plain);
    assert_eq!(
        text.value_text,
        "tagged\nerror (conflict): the next step lost a race\n"
    );
    // With `format: json` what completed travels as data.
    let mut as_json = request;
    as_json.format = Format::Json;
    let json = declarations.render_answer(Via::Cli, Some(&as_json), answer, TextStyle::Plain);
    assert_eq!(
        json.value_text,
        "error (conflict): the next step lost a race\n"
    );
    assert_eq!(json.answer.value(), Some(&json!("tagged")));
    // An answer with no request to render its value by still shows the failure.
    let unnamed = declarations.render_answer(Via::Cli, None, json.answer, TextStyle::Plain);
    assert_eq!(
        unnamed.value_text,
        "error (conflict): the next step lost a race\n"
    );
}

#[test]
fn every_latency_class_keeps_its_own_deadline_and_name() {
    let mut deadlines = Deadlines::default();
    for (number, class) in (1..).zip(LatencyClass::ALL) {
        assert_eq!(deadlines.get(class), None);
        deadlines.set(class, Some(Duration::from_millis(number)));
    }
    for (number, class) in (1..).zip(LatencyClass::ALL) {
        assert_eq!(deadlines.get(class), Some(Duration::from_millis(number)));
    }
    assert_eq!(
        serde_json::to_value(LatencyClass::ALL).unwrap(),
        json!([
            "local",
            "status",
            "completion",
            "picker",
            "read",
            "write",
            "search",
            "brief",
            "aggregate"
        ])
    );
}

#[test]
fn binding_uses_existing_declarations_and_rejects_schema_drift_and_duplicates() {
    let declarations = declarations();
    let mut table = OperationTable::new(declarations.clone());
    assert!(Arc::ptr_eq(table.declarations(), &declarations));
    assert!(table.bind("read", WrongInput).is_err());
    table.bind("read", Read).unwrap();
    assert!(table.bind("read", Read).is_err());
    assert!(std::ptr::eq(
        table.descriptions(),
        declarations.descriptions()
    ));
}

#[test]
fn rejected_rows_leave_existing_schemas_cli_tools_and_renderers_unchanged() {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare_tool(ToolFamily {
            name: "query".into(),
            access: command_surface::Access::Read,
            description: "Read synthetic values".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    let spec = || {
        OperationSpec::request(
            "first",
            &["first"],
            "query",
            "Read first",
            "Read a synthetic value",
        )
    };
    builder
        .declare::<Input, String>(spec(), |value, _| format!("first:{value}"))
        .unwrap();
    let before = serde_json::to_value(builder.descriptions()).unwrap();
    let tools = builder.mcp_tools();
    let mut invalid = spec();
    invalid.name = "second".into();
    invalid.command = vec!["second".into()];
    invalid.arguments = vec![ArgumentSpec::new(
        "text",
        ArgumentForm::Flag,
        "Invalid string flag",
    )];
    let error = builder
        .declare::<Input, String>(invalid, |value, _| format!("rejected:{value}"))
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::BadRequest);
    assert_eq!(
        serde_json::to_value(builder.descriptions()).unwrap(),
        before
    );
    assert_eq!(builder.mcp_tools(), tools);
    assert!(builder.parse_cli(&["second".into()], "missing").is_err());
    let second = OperationSpec::request(
        "second",
        &["second"],
        "query",
        "Read second",
        "Read another synthetic value",
    );
    builder
        .declare::<Input, String>(second, |value, _| format!("second:{value}"))
        .unwrap();
    let declarations = builder.finish();
    assert_eq!(
        declarations
            .render_text("first", &Answer::ok(json!("one")), TextStyle::Plain)
            .unwrap(),
        "first:one"
    );
    assert_eq!(
        declarations
            .render_text("second", &Answer::ok(json!("two")), TextStyle::Plain)
            .unwrap(),
        "second:two"
    );
    assert_eq!(
        declarations.mcp_tools()[0]["inputSchema"]["properties"]["operation"]["enum"],
        json!(["first", "second"])
    );
}

#[test]
fn a_failure_line_names_the_product_code() {
    let declarations = declarations();
    let failure =
        Failure::new(FailureKind::Conflict, "the next step lost a race").with_code("lost_race");
    let text = declarations.render_answer(
        Via::Cli,
        None,
        Answer::<Value>::error(failure),
        TextStyle::Plain,
    );
    assert_eq!(
        text.value_text,
        "error (conflict: lost_race): the next step lost a race\n"
    );
}

#[test]
fn a_correction_listed_as_a_next_call_is_shown_once() {
    let declarations = declarations();
    let correction = RunnableRequest::new("read", json!({"text": "fixed"}), "r-2");
    let failure = Failure::new(FailureKind::BadValue, "unknown text")
        .with_suggestion(Suggestion::Request(correction.clone()));
    let alone = declarations.render_answer(
        Via::Cli,
        None,
        Answer::<Value>::error(failure.clone()),
        TextStyle::Plain,
    );
    assert_eq!(alone.footer.matches("try: ").count(), 1, "{}", alone.footer);
    let listed = declarations.render_answer(
        Via::Cli,
        None,
        Answer::<Value>::error(failure).with_next("corrected", correction),
        TextStyle::Plain,
    );
    assert!(!listed.footer.contains("try: "), "{}", listed.footer);
    assert_eq!(
        listed.footer.matches("next: corrected: ").count(),
        1,
        "{}",
        listed.footer
    );
}

#[test]
fn bidirectional_overrides_in_product_text_are_escaped() {
    let declarations = declarations();
    let failure = Failure::new(
        FailureKind::BadValue,
        "name \u{202E}txt.exe\u{2066}x\u{2069}",
    );
    let text = declarations.render_answer(
        Via::Cli,
        None,
        Answer::<Value>::error(failure),
        TextStyle::Plain,
    );
    assert_eq!(
        text.value_text,
        "error (bad_value): name \\u{202e}txt.exe\\u{2066}x\\u{2069}\n"
    );
}

#[test]
fn controls_in_product_text_are_written_as_hex_escapes() {
    let declarations = declarations();
    let failure = Failure::new(FailureKind::BadValue, "red \u{1b}[31m bell \u{7} c1 \u{9b}");
    let text = declarations.render_answer(
        Via::Cli,
        None,
        Answer::<Value>::error(failure),
        TextStyle::Plain,
    );
    assert_eq!(
        text.value_text,
        "error (bad_value): red \\x1b[31m bell \\x07 c1 \\x9b\n"
    );
}
