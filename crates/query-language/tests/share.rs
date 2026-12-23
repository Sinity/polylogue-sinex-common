//! `share(CONDITION)`: its text, its refusals, its identity and its value.
use crate::support;
use query_language::{
    Error, ErrorKind, ast::*, bind::bind, catalog::FieldKind, complete::complete,
    format::format_query, identity::normal_form, parse::parse, scope::NodePath,
};

const GOAL: &str = "sessions | group by repo | agg count(), share(outcome:solved), share(cost > 1usd AND errors = 0) as cheap";

fn aggregates(query: &Query) -> &[Aggregate] {
    match &query.transforms.last().unwrap().kind {
        TransformKind::Aggregate { aggregates } => aggregates,
        other => panic!("{other:?}"),
    }
}
fn refusal(text: &str) -> Error {
    match parse(text, &support::polylogue()) {
        Err(error) => error,
        Ok(query) => panic!("{text} parsed as {query:?}"),
    }
}

#[test]
fn a_share_holds_a_condition_with_its_span_and_names_its_column() {
    let query = parse(GOAL, &support::polylogue()).unwrap();
    let aggregates = aggregates(&query);
    let columns: Vec<_> = aggregates.iter().map(Aggregate::column).collect();
    assert_eq!(columns, ["count", "share", "cheap"]);
    let AggregateFunction::Share(condition) = &aggregates[2].function else {
        panic!("{:?}", aggregates[2])
    };
    assert_eq!(
        &GOAL[condition.span.start..condition.span.end],
        "cost > 1usd AND errors = 0"
    );
    assert!(matches!(&condition.kind, ConditionKind::And { conditions } if conditions.len() == 2));
    let wire = serde_json::to_value(&query).unwrap();
    assert_eq!(serde_json::from_value::<Query>(wire).unwrap(), query);
}

#[test]
fn a_share_is_a_number_whose_condition_reads_the_grouped_rows() {
    let catalog = support::polylogue();
    let bound = bind(&parse(GOAL, &catalog).unwrap(), &catalog).unwrap();
    let after = &bound.typing().queries[0].transforms[1].after;
    for column in ["share", "cheap"] {
        assert_eq!(after.field(column).unwrap().field.kind, FieldKind::Number);
    }
    let left = NodePath::default()
        .field("transforms")
        .index(1)
        .field("kind")
        .field("aggregates")
        .index(2)
        .field("function")
        .field("share")
        .field("kind")
        .field("conditions")
        .index(0)
        .field("kind")
        .field("left");
    let operand = bound.typing().operand(&left).unwrap().unwrap();
    assert_eq!(operand.result.field.name, "cost");
    assert_eq!(operand.unit, Some("sessions"));
    // The column is an ordinary number to what follows.
    parse(&format!("{GOAL} | where cheap >= 0.5"), &catalog).unwrap();
}

#[test]
fn what_needs_more_than_the_row_is_refused_where_it_stands() {
    for inner in [
        "exists tool_calls(outcome:error)",
        "count(tool_calls) > 3",
        "seq(tool:Bash -> tool:Edit)",
        "near(messages) within 5m",
        "id in (messages | group by session)",
        "similar:\"a question\"",
        "query:failing",
        "in:result:kept",
        "session:origin:synthetic-id",
        "\"a phrase\"",
        "refactor*",
    ] {
        for (before, after) in [
            ("", ""),
            ("errors = 0 AND ", ""),
            ("NOT (", " OR errors = 0)"),
        ] {
            let text = format!("sessions | agg count, share({before}{inner}{after})");
            let error = refusal(&text);
            assert_eq!(error.kind, ErrorKind::InvalidQuery, "{text}: {error}");
            assert!(
                error.message.starts_with("share tests fields"),
                "{text}: {error}"
            );
            assert_eq!(error.position, text.find(inner).unwrap(), "{text}");
        }
    }
}

#[test]
fn a_share_condition_has_the_checks_of_where() {
    let prefix = "sessions | group by repo | agg share(";
    for (rest, kind) in [
        ("absent:x)", ErrorKind::UnknownField),
        ("cost + 5m > 1)", ErrorKind::InvalidQuery),
        (")", ErrorKind::InvalidQuery),
        ("errors = 0, cost > 1)", ErrorKind::InvalidQuery),
    ] {
        let error = refusal(&format!("{prefix}{rest}"));
        assert_eq!(error.kind, kind, "{rest}: {error}");
        assert!(error.position >= prefix.len(), "{rest}: {error:?}");
    }
    assert!(
        refusal("sessions | agg share")
            .message
            .contains("condition")
    );
    for (written, corrected) in [
        (
            "sessions | share(errors = 0)",
            "sessions | agg share(errors = 0)",
        ),
        (
            "sessions | agg share(errors = 0",
            "sessions | agg share(errors = 0)",
        ),
        (
            "sessions | agg share(errors = 0 and cost > 1)",
            "sessions | agg share(errors = 0 AND cost > 1)",
        ),
    ] {
        assert_eq!(refusal(written).suggestion.as_deref(), Some(corrected));
    }
}

#[test]
fn a_share_cannot_take_the_column_of_another_aggregate() {
    let catalog = support::polylogue();
    for (first, second) in [
        ("share(errors = 0)", "share(cost > 1)"),
        ("count() as share", "share(cost > 1)"),
        ("share(cost > 1)", "count() as share"),
        ("share(errors = 0) as x", "share(cost > 1) as x"),
    ] {
        let text = format!("sessions | agg {first}, {second}");
        let error = refusal(&text);
        assert_eq!(error.kind, ErrorKind::InvalidQuery, "{text}: {error}");
        assert_eq!(error.position, text.rfind(second).unwrap(), "{text}");
    }
    let mut query = parse(
        "sessions | agg share(errors = 0) as a, share(cost > 1) as b",
        &catalog,
    )
    .unwrap();
    let TransformKind::Aggregate { aggregates } = &mut query.transforms[0].kind else {
        panic!()
    };
    for aggregate in aggregates {
        aggregate.name = None;
    }
    let error = bind(&query, &catalog).unwrap_err();
    assert!(error.message.contains("both called `share`"), "{error}");
}

#[test]
fn a_built_tree_is_refused_by_the_same_rule() {
    let catalog = support::polylogue();
    let mut query = parse("sessions | agg share(errors = 0)", &catalog).unwrap();
    let TransformKind::Aggregate { aggregates } = &mut query.transforms[0].kind else {
        panic!()
    };
    let AggregateFunction::Share(condition) = &mut aggregates[0].function else {
        panic!()
    };
    condition.kind = ConditionKind::Text {
        text: "word".into(),
        mode: TextMode::Phrase,
    };
    assert!(
        bind(&query, &catalog)
            .unwrap_err()
            .message
            .contains("share")
    );
    assert!(format_query(&query, &catalog).is_err());
}

#[test]
fn identity_follows_the_condition_not_its_spelling() {
    let catalog = support::polylogue();
    let form = |condition: &str| {
        let text = format!("sessions | agg share({condition})");
        normal_form(&parse(&text, &catalog).unwrap(), &catalog).unwrap()
    };
    assert_eq!(
        form("cost > 1usd AND errors = 0"),
        form("(errors = 0 cost > 1.0)")
    );
    for other in ["errors = 1", "NOT errors = 0", "errors:known"] {
        assert_ne!(form("errors = 0"), form(other), "{other}");
    }
    assert_eq!(
        form("repo:x")["stages"][0]["kind"]["aggregates"][0],
        serde_json::json!({
            "arguments": [],
            "function": {"share": {"kind": {
                "field": "repo",
                "kind": "match",
                "value": {"kind": "scalar", "text": "x"},
            }}},
            "name": "share",
        })
    );
}

#[test]
fn completion_inside_a_share_offers_the_rows_fields() {
    let catalog = support::sinex();
    for text in [
        "commands | agg share(exit_c",
        "commands | group by cwd | agg share(exit_c",
        "commands | group by cwd | agg sum(duration) as total, share(exit_c",
        "events | union (commands | group by cwd | agg share(exit_c",
    ] {
        let got = complete(text, text.len(), &catalog);
        assert!(
            got.iter().any(|c| c.value == "exit_code"),
            "{text}: {got:?}"
        );
    }
    // A second `agg` reads the first one's columns.
    let text = "commands | group by cwd | agg sum(duration) as total | agg share(";
    let got = complete(text, text.len(), &catalog);
    assert!(got.iter().any(|c| c.value == "total"), "{got:?}");
    assert!(!got.iter().any(|c| c.value == "exit_code"), "{got:?}");
}

#[cfg(feature = "conformance")]
#[test]
fn a_share_leaves_unknown_rows_out_and_is_unknown_without_known_rows() {
    use query_language::conformance::{ReferenceEvaluator, Row, Scalar};
    let mut rows = Vec::new();
    for (count, errors) in [
        (6, Scalar::Number(0.)),
        (2, Scalar::Number(3.)),
        (2, Scalar::Unknown),
    ] {
        for _ in 0..count {
            rows.push(Row::new(format!("s{}", rows.len())).with("errors", errors.clone()));
        }
    }
    let data = [("sessions".to_string(), rows)].into();
    let catalog = support::polylogue();
    for (text, expected) in [
        ("sessions | agg share(errors = 0)", Scalar::Number(0.75)),
        ("sessions | agg share(NOT errors = 0)", Scalar::Number(0.25)),
        ("sessions | agg share(errors:known)", Scalar::Number(0.8)),
        // An unknown operand decides nothing beside a true or a false one.
        (
            "sessions | agg share(errors = 0 OR errors:unknown)",
            Scalar::Number(0.8),
        ),
        (
            "sessions where errors:unknown | agg share(errors = 0)",
            Scalar::Unknown,
        ),
        (
            "sessions where errors > 9 | agg share(errors = 0)",
            Scalar::Unknown,
        ),
    ] {
        let answer = ReferenceEvaluator::new(&data)
            .execute(&parse(text, &catalog).unwrap())
            .unwrap();
        assert_eq!(answer.rows[0].value("share"), expected, "{text}");
    }
}
