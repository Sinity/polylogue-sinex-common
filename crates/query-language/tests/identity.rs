use query_language::catalog::{Catalog, Field, FieldKind, Unit};
use query_language::{ast::*, identity::*};
use std::collections::BTreeMap;
fn catalog() -> Catalog {
    let mut c = Catalog::new("events");
    c.units.push(Unit {
        name: "events".into(),
        fields: vec![
            Field {
                name: "source".into(),
                kind: FieldKind::Text,
                ..Field::default()
            },
            Field {
                name: "host".into(),
                kind: FieldKind::Text,
                ..Field::default()
            },
            Field {
                name: "cost".into(),
                kind: FieldKind::Money,
                ..Field::default()
            },
            Field {
                name: "started".into(),
                kind: FieldKind::Time,
                ..Field::default()
            },
            Field {
                name: "ended".into(),
                kind: FieldKind::Time,
                ..Field::default()
            },
            Field {
                name: "duration".into(),
                kind: FieldKind::Duration,
                ..Field::default()
            },
        ],
        ..Unit::default()
    });
    c
}
fn condition(field: &str, value: &str, span: usize) -> Condition {
    Condition {
        span: Span {
            start: span,
            end: span + 1,
        },
        kind: ConditionKind::Match {
            field: field.into(),
            value: Value::scalar(value),
        },
    }
}
fn query(conditions: Vec<Condition>) -> Query {
    Query {
        source: Source::Unit {
            unit: "events".into(),
            implicit: false,
            condition: Some(Condition {
                span: Span::default(),
                kind: ConditionKind::And { conditions },
            }),
        },
        attach: vec![],
        transforms: vec![],
    }
}
#[test]
fn normal_form_ignores_spans_and_commutative_order() {
    let a = query(vec![
        condition("source", "alpha", 0),
        condition("host", "beta", 20),
    ]);
    let b = query(vec![
        condition("host", "beta", 0),
        condition("source", "alpha", 40),
    ]);
    assert_eq!(
        query_id(&a, &catalog(), &BTreeMap::new()).unwrap(),
        query_id(&b, &catalog(), &BTreeMap::new()).unwrap()
    );
    assert!(
        !normal_form(&a, &catalog())
            .unwrap()
            .to_string()
            .contains("span")
    );
}
#[test]
fn selection_and_parameter_types_change_identity() {
    let a = query(vec![condition("source", "alpha", 0)]);
    let mut b = a.clone();
    b.transforms.push(Transform {
        span: Span::default(),
        kind: TransformKind::Limit { count: 2 },
    });
    assert_ne!(
        query_id(&a, &catalog(), &BTreeMap::new()).unwrap(),
        query_id(&b, &catalog(), &BTreeMap::new()).unwrap()
    );
    assert_ne!(
        query_id(
            &a,
            &catalog(),
            &BTreeMap::from([("p".into(), "text".into())])
        )
        .unwrap(),
        query_id(
            &a,
            &catalog(),
            &BTreeMap::from([("p".into(), "duration".into())])
        )
        .unwrap()
    );
}
#[test]
fn normal_form_keeps_relative_time_and_namespace_literals() {
    let mut c = catalog();
    c.units[0].main_time = Some("started".into());
    let a = query_language::parse::parse(r#"events where since:7d AND source:"sx.events""#, &c)
        .unwrap();
    let text = normal_form(&a, &c).unwrap().to_string();
    assert!(text.contains("7d"));
    assert!(text.contains("sx.events"));
    assert!(a.namespaces().is_empty());
}

#[test]
fn associative_and_idempotent_conditions_share_identity() {
    let a = condition("source", "alpha", 0);
    let b = condition("host", "beta", 1);
    let nested = Condition {
        span: Span::default(),
        kind: ConditionKind::And {
            conditions: vec![a.clone(), b.clone()],
        },
    };
    assert_eq!(
        normal_form(&query(vec![a.clone(), nested]), &catalog()).unwrap(),
        normal_form(&query(vec![a, b]), &catalog()).unwrap()
    );
}

#[test]
fn scalar_spelling_is_canonical_only_for_declared_numeric_types() {
    for (field, a, b) in [("cost", "2.90", "2.9usd"), ("duration", "1.5s", "1500ms")] {
        assert_eq!(
            normal_form(&query(vec![condition(field, a, 0)]), &catalog()).unwrap(),
            normal_form(&query(vec![condition(field, b, 0)]), &catalog()).unwrap()
        );
    }
    assert_ne!(
        normal_form(&query(vec![condition("source", "001", 0)]), &catalog()).unwrap(),
        normal_form(&query(vec![condition("source", "1", 0)]), &catalog()).unwrap()
    );
}

#[test]
fn numeric_group_columns_canonicalize_in_the_result_relation() {
    let mut a = query(vec![]);
    a.transforms = vec![
        Transform {
            span: Span::default(),
            kind: TransformKind::Group {
                keys: vec![Column::field("source")],
            },
        },
        Transform {
            span: Span::default(),
            kind: TransformKind::Aggregate {
                aggregates: vec![Aggregate {
                    function: AggregateFunction::Sum,
                    arguments: vec![Expression::field("cost")],
                    name: None,
                }],
            },
        },
        Transform {
            span: Span::default(),
            kind: TransformKind::Where {
                condition: condition("sum_cost", "2.90", 0),
            },
        },
    ];
    let mut b = a.clone();
    if let TransformKind::Where { condition: c } = &mut b.transforms[2].kind {
        c.kind = ConditionKind::Match {
            field: "sum_cost".into(),
            value: Value::scalar("2.9usd"),
        };
    }
    assert_eq!(
        normal_form(&a, &catalog()).unwrap(),
        normal_form(&b, &catalog()).unwrap()
    );
}

#[test]
fn duration_gap_spellings_and_catalog_unknown_words_share_identity() {
    let sequence = |duration| Query {
        source: Source::Unit {
            unit: "events".into(),
            implicit: false,
            condition: Some(Condition {
                span: Span::default(),
                kind: ConditionKind::Sequence {
                    unit: "events".into(),
                    all: false,
                    steps: vec![
                        condition("source", "alpha", 0),
                        condition("source", "beta", 1),
                    ],
                    gaps: vec![Gap::Within {
                        distance: Distance::Time {
                            duration: Value::scalar(duration),
                        },
                    }],
                },
            }),
        },
        attach: vec![],
        transforms: vec![],
    };
    assert_eq!(
        normal_form(&sequence("1.5s"), &catalog()).unwrap(),
        normal_form(&sequence("1500ms"), &catalog()).unwrap()
    );
    let mut c = catalog();
    c.units[0].fields[0].unknown = query_language::catalog::UnknownRule::Word("missing".into());
    let a = query(vec![condition("source", "missing", 0)]);
    let b = query(vec![Condition {
        span: Span::default(),
        kind: ConditionKind::Match {
            field: "source".into(),
            value: Value::Unknown,
        },
    }]);
    assert_eq!(normal_form(&a, &c).unwrap(), normal_form(&b, &c).unwrap());
}

#[test]
fn stored_normal_form_has_feature_independent_canonical_bytes() {
    let q = query(vec![condition("source", "alpha", 42)]);
    let form = normal_form(&q, &catalog()).unwrap();
    let expected = r#"{"attach":[],"source":{"condition":{"kind":{"field":"source","kind":"match","value":{"kind":"scalar","text":"alpha"}}},"kind":"unit","unit":"events"},"stages":[]}"#;
    assert_eq!(serde_json::to_string(&form).unwrap(), expected);
    // This exact independent byte oracle is also exercised with preserve_order
    // enabled, as it is in product feature unions.
    let bytes = format!("[{expected},{{}}]");
    let expected_id = QueryId(*blake3::hash(bytes.as_bytes()).as_bytes());
    assert_eq!(
        query_id(&q, &catalog(), &BTreeMap::new()).unwrap(),
        expected_id
    );
    let mut reversed = form.clone();
    fn reverse(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                for value in fields.values_mut() {
                    reverse(value);
                }
                let entries: Vec<_> = std::mem::take(fields).into_iter().rev().collect();
                fields.extend(entries);
            }
            serde_json::Value::Array(values) => values.iter_mut().for_each(reverse),
            _ => {}
        }
    }
    reverse(&mut reversed);
    assert_ne!(reversed.to_string(), expected);
    assert_eq!(
        query_id_from_normal_form(&reversed, &BTreeMap::new()).unwrap(),
        expected_id
    );
}

#[test]
fn stored_identity_validates_normalization_and_parameter_types() {
    let form = normal_form(&query(vec![condition("source", "alpha", 0)]), &catalog()).unwrap();
    let declarations = BTreeMap::from([("input".into(), "text".into())]);
    assert_eq!(
        query_id_from_normal_form(&form, &declarations).unwrap(),
        query_id(
            &query(vec![condition("source", "alpha", 99)]),
            &catalog(),
            &declarations
        )
        .unwrap()
    );
    assert_ne!(
        query_id_from_normal_form(&form, &declarations).unwrap(),
        query_id_from_normal_form(&form, &BTreeMap::new()).unwrap()
    );
    let mut noncanonical = form.clone();
    noncanonical["span"] = serde_json::json!({"start":0,"end":1});
    assert!(query_id_from_normal_form(&noncanonical, &declarations).is_err());
    assert!(query_id_from_normal_form(&serde_json::json!(null), &declarations).is_err());
}

/// Spellings that differ only in an explicit name equal to the default name
/// are the same query.
#[test]
fn default_names_spelled_out_are_the_same_question() {
    let native = catalog();
    for (named, plain) in [
        ("events | fields source as source", "events | fields source"),
        (
            "events | group by source as source | agg sum(cost) as sum_cost",
            "events | group by source | agg sum(cost)",
        ),
    ] {
        let named_query = query_language::parse::parse(named, &native).unwrap();
        let plain_query = query_language::parse::parse(plain, &native).unwrap();
        assert_eq!(
            normal_form(&named_query, &native).unwrap(),
            normal_form(&plain_query, &native).unwrap(),
            "{named} / {plain}"
        );
    }
}

/// An expression literal's kind comes from its spelling, so quoted text that
/// spells a duration or number is a different value; equal durations remain
/// one question.
#[test]
fn quoted_expression_literals_keep_their_text_kind() {
    let native = catalog();
    let form = |text: &str| {
        normal_form(
            &query_language::parse::parse(text, &native).unwrap(),
            &native,
        )
        .unwrap()
    };
    for (typed, text) in [
        (
            "events | fields 1s as x",
            "events | fields \"1000000000ns\" as x",
        ),
        ("events | fields 5 as x", "events | fields \"5\" as x"),
        (
            "events | fields 2.90usd as x",
            "events | fields \"2.90usd\" as x",
        ),
    ] {
        assert_ne!(form(typed), form(text), "{typed} / {text}");
    }
    assert_eq!(
        form("events | fields 1s as x"),
        form("events | fields 1000ms as x")
    );
    // A field gives a compared value its kind, whatever its quotes.
    assert_eq!(
        form("events where duration = \"1s\""),
        form("events where duration = 1000ms")
    );
}

/// Each top-level pattern counts toward whether `matches` may follow, so a
/// repeated one is a different question.
#[test]
fn repeated_top_level_patterns_keep_their_count() {
    let native = crate::support::polylogue();
    let form = |text: &str| {
        normal_form(
            &query_language::parse::parse(text, &native).unwrap(),
            &native,
        )
        .unwrap()
    };
    assert_ne!(
        form("sessions where exists tool_calls()"),
        form("sessions where exists tool_calls() AND exists tool_calls()")
    );
    assert_ne!(
        form("sessions where seq(tool:Bash -> tool:Edit)"),
        form("sessions where seq(tool:Bash -> tool:Edit) seq(tool:Bash -> tool:Edit)")
    );
}

/// A parameter name starts with a letter or `_`; `$2.90` is an amount.
#[test]
fn dollar_amounts_are_not_parameters() {
    let native = catalog();
    let parse = |text: &str| query_language::parse::parse(text, &native).unwrap();
    let amount = parse("events where cost = $2.90");
    assert!(!format!("{amount:?}").contains("Parameter"), "{amount:?}");
    assert_eq!(
        normal_form(&amount, &native).unwrap(),
        normal_form(&parse("events where cost = 2.90usd"), &native).unwrap()
    );
    assert!(format!("{:?}", parse("events where cost = $limit")).contains("Parameter"));
    assert!(format!("{:?}", parse("events where cost = $_limit")).contains("Parameter"));
    let mut written = parse("events where host = $name");
    let Source::Unit {
        condition: Some(condition),
        ..
    } = &mut written.source
    else {
        panic!("no condition");
    };
    if let ConditionKind::Compare {
        right: Expression::Value { value },
        ..
    } = &mut condition.kind
    {
        *value = Value::Parameter {
            name: "2.90".into(),
        };
    } else {
        panic!("not a comparison: {condition:?}");
    }
    assert!(query_language::format::format_query(&written, &native).is_err());
}

#[test]
fn restored_and_expanded_rows_type_their_literals() {
    let c = catalog();
    let form =
        |text: &str| normal_form(&query_language::parse::parse(text, &c).unwrap(), &c).unwrap();
    for (source, field) in [
        ("events | group by host | first 1", "duration"),
        (
            "events where exists events(host:x) | matches",
            "step.duration",
        ),
        (
            "events where exists events(host:x) | matches",
            "parent.duration",
        ),
    ] {
        let with = |value: &str| form(&format!("{source} | where {field} = {value}"));
        assert_eq!(with("1s"), with("1000ms"));
        assert_ne!(with("1s"), with("2s"));
    }
}
