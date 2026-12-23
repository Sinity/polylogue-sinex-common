use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Deserialize, Serialize, JsonSchema)]
struct Query {
    query: Option<String>,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FixedResponse {
    count: u64,
}
static RENDERED: AtomicUsize = AtomicUsize::new(0);
fn render(value: &FixedResponse, _: TextStyle) -> String {
    RENDERED.fetch_add(1, Ordering::SeqCst);
    format!("count: {}\n", value.count)
}
fn declarations() -> std::sync::Arc<OperationDeclarations> {
    let mut declarations = OperationDeclarations::builder("example", Deadlines::default());
    declarations
        .declare_tool(ToolFamily {
            name: "query".into(),
            access: command_surface::Access::Read,
            description: "Read values".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    let spec = OperationSpec::request(
        "query",
        &["find"],
        "query",
        "Find values",
        "Exercise response validation",
    );
    declarations
        .declare::<Query, FixedResponse>(spec, render)
        .unwrap();
    declarations.finish()
}

#[test]
fn response_validation_decodes_without_rendering_or_changing_the_answer() {
    let declarations = declarations();
    RENDERED.store(0, Ordering::SeqCst);
    for mut answer in [
        Answer::ok(json!({"count":3})),
        Answer::empty(json!({"count":0})),
        Answer::degraded(json!({"count":2}), vec!["incomplete source".into()]),
        Answer::error(Failure::new(FailureKind::Io, "unavailable")),
    ] {
        answer.envelope.used_tokens = Some(77);
        answer.envelope.notes.push("preserved".into());
        let original = answer.clone();
        declarations.validate_answer("query", &answer).unwrap();
        assert_eq!(answer, original);
    }
    assert_eq!(RENDERED.load(Ordering::SeqCst), 0);
    for value in [
        json!({"count":"wrong"}),
        json!({}),
        json!({"count":3,"extra":true}),
        Value::Null,
    ] {
        for answer in [
            Answer::ok(value.clone()),
            Answer::empty(value.clone()),
            Answer::degraded(value, vec!["incomplete source".into()]),
        ] {
            assert_eq!(
                declarations
                    .validate_answer("query", &answer)
                    .unwrap_err()
                    .kind,
                FailureKind::Io
            );
            assert!(
                declarations
                    .render_text("query", &answer, TextStyle::Plain)
                    .is_err()
            );
        }
    }
    assert_eq!(RENDERED.load(Ordering::SeqCst), 0);
    let answer = Answer::ok(json!({"count":3})).with_note("note");
    assert_eq!(
        declarations
            .render_text("query", &answer, TextStyle::Plain)
            .unwrap(),
        "count: 3\n"
    );
    assert_eq!(RENDERED.load(Ordering::SeqCst), 1);
    let footer = declarations.render_footer(Via::Cli, &answer);
    assert!(footer.contains("note"));
    assert_eq!(RENDERED.load(Ordering::SeqCst), 1);
    let request = RunnableRequest::new("query", json!({}), "r");
    let rendered = declarations.render_answer(Via::Cli, Some(&request), answer, TextStyle::Plain);
    assert_eq!(rendered.footer, footer);
    assert_eq!(RENDERED.load(Ordering::SeqCst), 2);
    assert!(
        declarations
            .validate_answer("unknown", &Answer::ok(json!({"count":3})))
            .is_err()
    );
}
