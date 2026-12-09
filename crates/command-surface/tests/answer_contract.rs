//! The answer contract on every surface: the envelope, outcomes, failures
//! that teach, value states and the model's single view of the rows.
use crate::cli::cli;
use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Find {
    query: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
struct Rows {
    rows: Vec<String>,
}

/// Answers by the query text: `gap` reads a source with a gap, `degraded-
/// blank` is degraded naming nothing, `unknown` fails with a field the
/// catalog does not have.
struct Search;
fn search_spec() -> OperationSpec {
    OperationSpec {
        failures: vec![FailureKind::UnknownField],
        ..OperationSpec::request(
            "find",
            &["find"],
            "query",
            "Search synthetic rows",
            "The query language's one read",
        )
    }
}
fn search_render_text(rows: &Rows, _style: TextStyle) -> String {
    rows.rows.iter().map(|row| format!("{row}\n")).collect()
}
impl Operation for Search {
    type Request = Find;
    type Response = Rows;

    fn execute(
        &self,
        request: Find,
        _context: RequestContext,
    ) -> OperationFuture<'_, Answer<Rows>> {
        Box::pin(async move {
            let rows = Rows {
                rows: vec!["row-one-unique".into()],
            };
            match request.query.as_str() {
                "gap" => {
                    let mut answer = Answer::ok(rows);
                    answer.envelope.count = Some(Count::exact(5));
                    answer.envelope.shown = Some(1);
                    answer.envelope.coverage = vec![SourceCoverage {
                        source: "shell".into(),
                        state: CoverageState::Gap {
                            reason: "overflow".into(),
                        },
                        not_complete: vec![],
                    }];
                    answer
                }
                "degraded-blank" => Answer::degraded(rows, vec![]),
                "degraded" => {
                    let mut answer = Answer::degraded(rows, vec!["the shell source".into()]);
                    answer.envelope.count = Some(Count::exact(4));
                    answer.envelope.facets = vec![Facet {
                        field: "repo".into(),
                        counts: vec![FacetCount {
                            value: "sinex".into(),
                            count: 4,
                        }],
                        lower_bound: false,
                    }];
                    answer
                }
                "long" => Answer::ok(Rows {
                    rows: (0..100)
                        .map(|n| format!("row {n} of a long answer"))
                        .collect(),
                }),
                "unknown" => {
                    let query = "sessions where reop:sinex";
                    let error = query_language::Error::new(
                        query_language::ErrorKind::UnknownField,
                        "unknown field \"reop\" for sessions",
                        15,
                    )
                    .length(10)
                    .suggestion("sessions where repo:sinex")
                    .candidates(vec!["repo".into(), "role".into()]);
                    Answer::error(Failure::from_query_error(error, query))
                }
                _ => {
                    let mut answer = Answer::ok(rows);
                    answer.envelope.count = Some(Count::exact(3));
                    answer.envelope.shown = Some(1);
                    answer.envelope.left_out.push(LeftOut {
                        what: "rows".into(),
                        count: 2,
                        expand: Some(RunnableRequest::new(
                            "find",
                            json!({"query": "rest"}),
                            "page-2",
                        )),
                    });
                    answer
                }
            }
        })
    }
}

fn table() -> OperationTable {
    table_with(Search, search_spec(), search_render_text)
}
fn table_with<O: Operation<Request = Find>>(
    operation: O,
    spec: OperationSpec,
    render: fn(&O::Response, TextStyle) -> String,
) -> OperationTable {
    let mut declarations = OperationDeclarations::builder("example", Deadlines::default());
    for option in RequestOption::ALL {
        declarations.accept(option);
    }
    declarations
        .declare_tool(ToolFamily {
            name: "query".into(),
            access: command_surface::Access::Read,
            description: "Search rows".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    declarations
        .declare::<Find, O::Response>(spec, render)
        .unwrap();
    let mut table = OperationTable::new(declarations.finish());
    table.bind("find", operation).unwrap();
    table
}
fn find(query: &str) -> RunnableRequest {
    RunnableRequest::new("find", json!({ "query": query }), "r-1")
}
async fn tool_call(table: &OperationTable, query: &str, format: &str) -> Value {
    table
        .mcp(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": "example_query",
                "arguments": {"arguments": {"query": query}, "request_id": "r-1", "format": format}
            }}),
            CancellationToken::new(),
        )
        .await["result"]
        .clone()
}

#[tokio::test]
async fn once() {
    let table = table();
    let text = tool_call(&table, "rows", "text").await;
    let shown = text["content"][0]["text"].as_str().unwrap();
    assert_eq!(shown.matches("row-one-unique").count(), 1, "{shown}");
    assert!(text["structuredContent"].get("value").is_none());
    assert_eq!(text["structuredContent"]["count"]["value"], 3);
    // The text ends with what was left out, written as the tool call that reads it.
    assert!(shown.contains("shown 1 of 3"));
    assert!(shown.contains(
        r#"left out: 2 entries of rows; read them: example_query {"arguments":{"query":"rest"},"request_id":"page-2"}"#
    ));
    let json = tool_call(&table, "rows", "json").await;
    assert_eq!(
        json["structuredContent"]["value"]["rows"],
        json!(["row-one-unique"])
    );
    // "Rows travel as data only with `format: json`. Over MCP the text is
    // the model's view and the envelope is `structuredContent`; the rows and
    // the text are never both sent, so a model reads each row once."
    // (README, Answers: Text and data.)
    let shown = json["content"][0]["text"].as_str().unwrap();
    assert_eq!(shown.matches("row-one-unique").count(), 0, "{shown}");
    assert!(shown.contains("shown 1 of 3"));
}

#[tokio::test]
async fn text_answers_read_back() {
    let table = table();
    let text = tool_call(&table, "rows", "text").await;
    let structured = text["structuredContent"].clone();
    assert_eq!(structured["value_in_text"], true);
    let read: Answer<Option<Rows>> = serde_json::from_value(structured.clone()).unwrap();
    assert_eq!(read.value(), Some(&None));
    assert!(read.envelope.value_in_text);
    assert_eq!(read.envelope.count, Some(Count::exact(3)));
    // A reader that expects the rows is told where they are.
    let error = serde_json::from_value::<Answer<Rows>>(structured)
        .unwrap_err()
        .to_string();
    assert!(error.contains("text part"), "{error}");
    let json = tool_call(&table, "rows", "json").await;
    let read: Answer<Option<Rows>> =
        serde_json::from_value(json["structuredContent"].clone()).unwrap();
    assert_eq!(
        read.value(),
        Some(&Some(Rows {
            rows: vec!["row-one-unique".into()]
        }))
    );
}

#[tokio::test]
async fn degraded_counts_are_lower_bounds() {
    let table = table();
    let answer = table
        .call(find("degraded"), Via::Cli, CancellationToken::new())
        .await;
    assert!(answer.envelope.count.unwrap().lower_bound);
    assert!(answer.envelope.facets[0].lower_bound);
    let complete = table
        .call(find("rows"), Via::Cli, CancellationToken::new())
        .await;
    assert!(!complete.envelope.count.unwrap().lower_bound);
}

#[tokio::test]
async fn lower_bound_under_gaps() {
    let table = table();
    let answer = table
        .call(find("gap"), Via::Cli, CancellationToken::new())
        .await;
    assert_eq!(
        answer.envelope.count,
        Some(Count {
            value: 5,
            lower_bound: true
        })
    );
    let cli = cli(
        &table,
        &["find", "--query", "gap"].map(str::to_string),
        "r-1",
        CancellationToken::new(),
    )
    .await;
    assert!(
        cli.stderr.contains("shown 1 of at least 5"),
        "{}",
        cli.stderr
    );
    assert!(cli.stderr.contains("coverage: shell gap (overflow)"));
}

#[tokio::test]
async fn degraded_names_missing() {
    let table = table();
    let answer = table
        .call(find("degraded-blank"), Via::Cli, CancellationToken::new())
        .await;
    assert_eq!(answer.failure().unwrap().kind, FailureKind::Io);
    let missing = json!({"outcome": "degraded", "value": 1});
    assert!(serde_json::from_value::<Answer<Value>>(missing).is_err());
    let named = Answer::degraded(json!(1), vec!["the shell source".into()]);
    let wire = serde_json::to_value(&named).unwrap();
    assert_eq!(wire["missing"], json!(["the shell source"]));
    assert_eq!(
        serde_json::from_value::<Answer<Value>>(wire).unwrap(),
        named
    );
}

#[tokio::test]
async fn error_teaches() {
    let table = table();
    let cli = cli(
        &table,
        &["find", "--query", "unknown"].map(str::to_string),
        "r-1",
        CancellationToken::new(),
    )
    .await;
    assert_eq!(cli.exit_code, 2);
    assert_eq!(
        cli.stderr,
        concat!(
            "error (unknown_field): unknown field \"reop\" for sessions\n",
            "sessions where reop:sinex\n",
            "               ^^^^^^^^^^\n",
            "did you mean: sessions where repo:sinex\n",
            "candidates: repo · role\n",
        )
    );
    let mcp = tool_call(&table, "unknown", "text").await;
    assert_eq!(mcp["isError"], true);
    let error = &mcp["structuredContent"]["error"];
    assert_eq!(error["kind"], "unknown_field");
    assert_eq!(error["position"], json!({"offset": 15, "length": 10}));
    assert_eq!(
        error["suggestion"],
        json!({"query": "sessions where repo:sinex"})
    );
    assert_eq!(error["candidates"], json!(["repo", "role"]));
}

#[test]
fn query_error_converts_once() {
    use query_language::{Error, ErrorKind};
    for (kind, expected) in [
        (ErrorKind::InvalidQuery, FailureKind::InvalidQuery),
        (ErrorKind::UnknownField, FailureKind::UnknownField),
        (ErrorKind::BadValue, FailureKind::BadValue),
        (ErrorKind::NotAQuery, FailureKind::NotAQuery),
        (ErrorKind::Ambiguous, FailureKind::Ambiguous),
        (ErrorKind::StaleCursor, FailureKind::StaleCursor),
    ] {
        let error = Error::new(kind, "synthetic", 4)
            .length(6)
            .hint("a hint")
            .candidates(vec!["near".into()]);
        let failure = Failure::from_query_error(error, "abc reop:x more");
        assert_eq!(failure.kind, expected);
        assert_eq!(failure.kind.name(), kind.code());
        assert_eq!(
            failure.position,
            Some(InputSpan {
                offset: 4,
                length: 6
            })
        );
        assert_eq!(failure.caret(), Some("abc reop:x more\n    ^^^^^^"));
        assert_eq!(failure.candidates(), ["near"]);
        assert_eq!(failure.hint.as_deref(), Some("a hint"));
        assert_eq!(failure.suggestion(), None);
    }
}

#[tokio::test]
async fn caller_is_echoed_in_every_answer() {
    let table = table();
    let authorship = Authorship {
        author: Author::Agent(AgentSession::parse("codex:thread").unwrap()),
        via: Via::Mcp,
    };
    let answer = table
        .call_as(
            find("rows"),
            Via::Mcp,
            Caller::authenticated("codex:thread", ()).with_authorship(authorship.clone()),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(answer.envelope.caller, Some(authorship));
    let wire = serde_json::to_value(&answer).unwrap();
    assert_eq!(
        wire["caller"],
        json!({"author": "agent:codex:thread", "via": "mcp"})
    );
}

#[test]
fn answer_wire_keeps_outcome_value_and_envelope_apart() {
    for answer in [
        Answer::ok(Value::Null),
        Answer::empty(json!([])),
        Answer::degraded(json!([1]), vec!["one source".into()]),
        Answer::error(Failure::new(FailureKind::NotFound, "missing")),
        Answer::error_after(json!([1]), Failure::new(FailureKind::Refused, "refused")),
    ] {
        let mut answer = answer.with_note("a note");
        answer.envelope.read_as = Some("rows in the synthetic unit".into());
        answer.envelope.positions = vec![ReadAt {
            product: "example".into(),
            position: Position::new("g1", 12),
            lag: Some(0),
        }];
        answer.envelope.used_tokens = Some(40);
        let wire = serde_json::to_value(&answer).unwrap();
        assert_eq!(wire["outcome"], answer.outcome.name());
        assert_eq!(
            serde_json::from_value::<Answer<Value>>(wire).unwrap(),
            answer
        );
    }
    // README, "One answer contract": a value beside an error is what
    // completed before the failure.
    let error_with_value = json!({"outcome": "error", "error": {"kind": "io", "message": "x", "retryable": false}, "value": [1]});
    assert_eq!(
        serde_json::from_value::<Answer<Value>>(error_with_value)
            .unwrap()
            .outcome,
        Outcome::ErrorAfter {
            value: json!([1]),
            error: Failure::new(FailureKind::Io, "x"),
        }
    );
    let error_without_failure = json!({"outcome": "error", "value": [1]});
    assert!(serde_json::from_value::<Answer<Value>>(error_without_failure).is_err());
    let ok_without_value = json!({"outcome": "ok"});
    assert!(serde_json::from_value::<Answer<Value>>(ok_without_value).is_err());
}

#[test]
fn unmeasured_never_zero() {
    let missing: Vec<ValueState<u64>> = vec![
        ValueState::Unknown { reason: None },
        ValueState::Unknown {
            reason: Some("timed out".into()),
        },
        ValueState::NotRecorded,
        ValueState::Unavailable {
            reason: "offline".into(),
        },
        ValueState::NotApplicable,
        ValueState::Pending,
        ValueState::Deferred { command: None },
        ValueState::Error {
            reason: "bad input".into(),
        },
        ValueState::Stale {
            value: None,
            reason: "source moved".into(),
        },
    ];
    for state in missing {
        assert_eq!(state.value(), None);
        assert!(!state.text().contains(char::is_numeric), "{}", state.text());
    }
    assert_eq!(ValueState::known(0).text(), "0");
    let ratio = Number::ratio(
        3.0,
        Denominator {
            count: 0,
            unit: "sessions".into(),
            query: "sessions since:7d".into(),
        },
        "usd",
    );
    assert_eq!(ratio.value.reason(), Some("zero denominator"));
    let wire = serde_json::to_value(&ratio).unwrap();
    assert_eq!(wire["state"], "unknown");
    assert!(wire.get("value").is_none());
    assert_eq!(serde_json::from_value::<Number>(wire).unwrap(), ratio);
    let forged = json!({"state": "unknown", "reason": "x", "value": 0, "unit": "usd"});
    assert!(serde_json::from_value::<Number>(forged).is_err());
    let partial = json!({"state": "partial", "value": 3.0, "unknown": 2, "unit": "sessions"});
    let number: Number = serde_json::from_value(partial).unwrap();
    assert_eq!(number.value.text(), "≥ 3 (2 unknown)");
}

#[test]
fn value_states_round_trip_each_variant() {
    let variants: Vec<(ValueState<u64>, &str, Option<u64>)> = vec![
        (ValueState::known(0), "value", Some(0)),
        (ValueState::Unknown { reason: None }, "unknown", None),
        (
            ValueState::Unknown {
                reason: Some("not measured".into()),
            },
            "unknown",
            None,
        ),
        (ValueState::NotRecorded, "not_recorded", None),
        (
            ValueState::Unavailable {
                reason: "offline".into(),
            },
            "unavailable",
            None,
        ),
        (ValueState::NotApplicable, "not_applicable", None),
        (
            ValueState::Partial {
                value: 3,
                unknown: 2,
            },
            "partial",
            Some(3),
        ),
        (ValueState::Inferred { value: 4 }, "inferred", Some(4)),
        (ValueState::Pending, "pending", None),
        (ValueState::Deferred { command: None }, "deferred", None),
        (
            ValueState::deferred("polylogue session:s --fields cost --deadline none"),
            "deferred",
            None,
        ),
        (
            ValueState::Error {
                reason: "corrupt".into(),
            },
            "error",
            None,
        ),
        (
            ValueState::Stale {
                value: None,
                reason: "reindexed".into(),
            },
            "stale",
            None,
        ),
        (
            ValueState::Stale {
                value: Some(9),
                reason: "reindexed".into(),
            },
            "stale",
            Some(9),
        ),
        (ValueState::Inherited { value: 7 }, "inherited", Some(7)),
    ];
    for (state, name, expected_value) in variants {
        assert_eq!(state.name(), name);
        assert_eq!(state.value().copied(), expected_value);
        let wire = serde_json::to_value(&state).unwrap();
        assert_eq!(wire["state"], name);
        if expected_value.is_none() {
            assert!(wire.get("value").is_none(), "{wire}");
        }
        let round_tripped: ValueState<u64> = serde_json::from_value(wire).unwrap();
        assert_eq!(round_tripped, state);
    }
    assert!(
        ValueState::<u64>::deferred("polylogue session:s --fields cost --deadline none")
            .is_deferred()
    );
    assert_eq!(
        ValueState::<u64>::deferred("polylogue session:s --fields cost --deadline none")
            .deferred_command(),
        Some("polylogue session:s --fields cost --deadline none")
    );
    assert!(
        !ValueState::<u64>::Unknown {
            reason: Some("deferred by user".into()),
        }
        .is_deferred()
    );
    assert!(
        serde_json::from_value::<ValueState<u64>>(json!({"state": "deferred", "value": 0}))
            .is_err()
    );
    assert!(
        serde_json::from_value::<ValueState<u64>>(json!({"state": "unknown", "value": 0})).is_err()
    );
}

#[test]
fn coverage_states_round_trip() {
    for state in [
        CoverageState::Complete,
        CoverageState::Gap {
            reason: "overflow".into(),
        },
        CoverageState::Unknown,
        CoverageState::OutsideSpan,
        CoverageState::NotYet,
        CoverageState::Excluded,
        CoverageState::Unavailable {
            cause: "offline".into(),
        },
    ] {
        let source = SourceCoverage {
            source: "shell".into(),
            state: state.clone(),
            not_complete: vec![CoverageInterval {
                start: "2026-11-01T10:00:00Z".parse().unwrap(),
                end: "2026-11-01T11:00:00Z".parse().unwrap(),
                state: state.clone(),
            }],
        };
        let wire = serde_json::to_value(&source).unwrap();
        assert_eq!(
            serde_json::from_value::<SourceCoverage>(wire).unwrap(),
            source
        );
        assert_eq!(source.is_complete(), state.is_complete());
    }
}

#[test]
fn coverage_footer_uses_the_typed_state_and_detail() {
    let mut answer = Answer::ok(Value::Null);
    answer.envelope.coverage = vec![SourceCoverage {
        source: "terminal".into(),
        state: CoverageState::Unavailable {
            cause: "offline".into(),
        },
        not_complete: vec![CoverageInterval {
            start: "2026-11-01T10:00:00Z".parse().unwrap(),
            end: "2026-11-01T11:00:00Z".parse().unwrap(),
            state: CoverageState::Gap {
                reason: "overflow".into(),
            },
        }],
    }];
    let rendered = table().render_answer(Via::Cli, None, answer, TextStyle::Plain);
    assert!(
        rendered
            .footer
            .contains("coverage: terminal unavailable (offline)"),
        "{}",
        rendered.footer
    );
    assert!(rendered.footer.contains("gap"), "{}", rendered.footer);
    assert!(!rendered.footer.contains("complete"), "{}", rendered.footer);
}

#[test]
fn rendering_preserves_an_operations_complete_response() {
    let mut request = find("long");
    request.budget_tokens = TokenBudget::Tokens(1);
    let rows = Rows {
        rows: vec!["a whole entry\nwith its detail".into()],
    };
    let answer = Answer::ok(serde_json::to_value(rows).unwrap());
    let rendered = table().render_answer(Via::Cli, Some(&request), answer, TextStyle::Plain);
    assert_eq!(rendered.value_text, "a whole entry\nwith its detail\n");
    assert!(rendered.answer.envelope.left_out.is_empty());
}
