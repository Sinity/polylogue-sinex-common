use crate::support;
use query_language::{
    ErrorKind,
    ast::*,
    bind::{BoundQuery, bind},
    catalog::*,
    identity::query_id,
    parse::parse,
    scope::{NodePath, Origin, PathElement, TypeRule},
};
use std::{collections::BTreeMap, sync::Arc};

fn field(name: &str, kind: FieldKind) -> Field {
    Field {
        name: name.into(),
        kind,
        ..Field::default()
    }
}
fn catalog(unit: &str) -> Catalog {
    let mut catalog = Catalog::new(unit);
    catalog.units.push(Unit {
        name: unit.into(),
        main_time: Some("when".into()),
        fields: vec![
            field("id", FieldKind::Reference),
            field("cwd", FieldKind::Text),
            field("command", FieldKind::Text),
            field("n", FieldKind::Integer),
            field("cost", FieldKind::Money),
            field("elapsed", FieldKind::Duration),
            field("when", FieldKind::Time),
            field("payload.key", FieldKind::Json),
            Field {
                name: "state".into(),
                kind: FieldKind::Text,
                values: vec!["open".into(), "closed".into()],
                ..Field::default()
            },
        ],
        ..Unit::default()
    });
    catalog.units.push(Unit {
        name: "children".into(),
        fields: vec![field("command", FieldKind::Integer)],
        ..Unit::default()
    });
    catalog
}
#[test]
fn unknown_field_keeps_the_correction_and_only_lists_small_scopes() {
    let mut catalog = catalog("events");
    let small = parse("children | fields missing", &catalog).unwrap_err();
    assert!(small.message.ends_with("; fields: command"));

    let fields = &mut catalog.units[0].fields;
    fields.extend((0..2000).map(|i| field(&format!("payload.attribute_{i}"), FieldKind::Text)));
    fields.push(field("event_type", FieldKind::Text));
    let text = "events where event_typ = command.executed";
    let error = parse(text, &catalog).unwrap_err();
    assert_eq!(error.kind, ErrorKind::UnknownField);
    assert_eq!(
        &text[error.position..error.position + error.length],
        "event_typ"
    );
    assert_eq!(error.candidates, ["event_type"]);
    assert_eq!(
        error.suggestion.as_deref(),
        Some("events where event_type = command.executed")
    );
    assert!(error.message.contains("event_type"));
    assert!(serde_json::to_vec(&error).unwrap().len() < 512);

    let missing = parse("events | fields missing", &catalog).unwrap_err();
    assert!(missing.hint.unwrap().contains("completion"));
    assert!(missing.message.len() < 100);
}

fn checked(text: &str, catalog: &Catalog) -> BoundQuery {
    bind(&parse(text, catalog).unwrap(), catalog).unwrap()
}
fn transform(index: usize) -> NodePath {
    NodePath::default()
        .field("transforms")
        .index(index)
        .field("kind")
}
fn value_at<'a>(root: &'a serde_json::Value, path: &NodePath) -> &'a serde_json::Value {
    path.0.iter().fold(root, |value, part| match part {
        PathElement::Field(name) => &value[name],
        PathElement::Index(index) => &value[*index],
    })
}
#[test]
fn group_scopes_keep_types_closed_values_lineage_and_raw_text() {
    for unit in ["sessions", "events"] {
        let catalog = catalog(unit);
        let text = format!(
            "{unit} | group by cwd,state | agg count,min(command),avg(n),avg(cost),avg(elapsed),histogram(state),corr(n,n) | where cwd:001 | group by cwd | agg sum(count)"
        );
        let bound = checked(&text, &catalog);
        let scopes = &bound.typing().queries[0];
        let grouped = &scopes.transforms[0].after;
        assert_eq!(scopes.source.unit.as_deref(), Some(unit));
        assert!(grouped.unit.is_none());
        assert_eq!(
            grouped
                .fields
                .iter()
                .map(|field| field.field.name.as_str())
                .collect::<Vec<_>>(),
            ["count", "cwd", "state"]
        );
        assert_eq!(grouped.field("cwd").unwrap().field.kind, FieldKind::Text);
        assert_eq!(
            grouped.field("state").unwrap().field.values,
            ["open", "closed"]
        );
        assert!(matches!(&grouped.field("cwd").unwrap().origin,
            Origin::Group { operand, input } if operand == &transform(0).field("keys").index(0)
                && matches!(&input.origin, Origin::Catalog { unit: actual, field } if actual == unit && field == "cwd")));
        let aggregates = &scopes.transforms[1].after;
        for (name, kind) in [
            ("count", FieldKind::Integer),
            ("min_command", FieldKind::Text),
            ("avg_n", FieldKind::Number),
            ("avg_cost", FieldKind::Money),
            ("avg_elapsed", FieldKind::Duration),
            ("histogram_state", FieldKind::Json),
            ("corr_n_n", FieldKind::Number),
        ] {
            assert_eq!(aggregates.field(name).unwrap().field.kind, kind, "{name}");
        }
        let final_scope = &scopes.transforms.last().unwrap().after;
        assert_eq!(
            final_scope.field("sum_count").unwrap().field.kind,
            FieldKind::Integer
        );
        assert!(matches!(&final_scope.field("sum_count").unwrap().origin,
            Origin::Aggregate { inputs, rule: TypeRule::Input(0), .. }
                if inputs[0].field.name == "count" && inputs[0].field.kind == FieldKind::Integer));
        let tree = serde_json::to_value(bound.query()).unwrap();
        assert_eq!(
            tree["transforms"][2]["kind"]["condition"]["kind"]["value"]["text"],
            "001"
        );
        for operand in bound.typing().operands() {
            assert!(
                !value_at(&tree, &operand.path).is_null(),
                "{:?}",
                operand.path
            );
        }
        let one = checked(&format!("{unit} | group by cwd | where cwd:1"), &catalog);
        let padded = checked(&format!("{unit} | group by cwd | where cwd:001"), &catalog);
        assert_ne!(
            query_id(one.query(), &catalog, &BTreeMap::new()).unwrap(),
            query_id(padded.query(), &catalog, &BTreeMap::new()).unwrap()
        );
    }
}
#[test]
fn repeated_groups_have_distinct_structural_origins_and_json_stays_json() {
    let catalog = catalog("events");
    let bound = checked(
        "events | group by payload.key | agg min(payload.key) | group by min_payload_key | where min_payload_key:001",
        &catalog,
    );
    let scopes = &bound.typing().queries[0];
    let final_field = scopes.transforms[2].after.field("min_payload_key").unwrap();
    assert_eq!(final_field.field.kind, FieldKind::Json);
    let Origin::Group { operand, input } = &final_field.origin else {
        panic!("group origin")
    };
    assert_eq!(operand, &transform(2).field("keys").index(0));
    let Origin::Aggregate {
        at, inputs, rule, ..
    } = &input.origin
    else {
        panic!("aggregate origin")
    };
    assert_eq!(at, &transform(1).field("aggregates").index(0));
    assert_eq!(*rule, TypeRule::Input(0));
    assert_eq!(inputs[0].field.name, "payload.key");
    assert!(
        matches!(&inputs[0].origin, Origin::Catalog { unit, field } if unit == "events" && field == "payload.key")
    );
    let (_, retained) = bound.into_parts();
    assert_eq!(retained.queries.len(), 1);
}
#[test]
fn nested_and_related_uses_have_their_actual_unit_and_distinct_addresses() {
    let catalog = catalog("events");
    let bound = checked(
        "events where exists children(command:001) AND count(children where command:002) >= 1 | group by cwd | where cwd in (command:003)",
        &catalog,
    );
    let typing = bound.typing();
    assert_eq!(typing.queries.len(), 2);
    let nested_path = transform(1).field("condition").field("kind").field("query");
    assert_eq!(
        typing.query(&nested_path).unwrap().source.unit.as_deref(),
        Some("events")
    );
    assert!(
        typing
            .query(&nested_path)
            .unwrap()
            .source
            .field("command")
            .is_some()
    );
    let children: Vec<_> = typing
        .operands()
        .filter(|operand| operand.unit == Some("children"))
        .collect();
    assert_eq!(children.len(), 2);
    assert!(
        children
            .iter()
            .all(|operand| operand.result.field.kind == FieldKind::Integer)
    );
    assert_ne!(children[0].path, children[1].path);
    let nested = typing
        .operands()
        .find(|operand| {
            operand.path
                == nested_path
                    .field("source")
                    .field("condition")
                    .field("kind")
                    .field("field")
        })
        .unwrap();
    assert_eq!(nested.result.field.kind, FieldKind::Text);
    let tree = serde_json::to_value(bound.query()).unwrap();
    for operand in typing.operands() {
        assert!(!value_at(&tree, &operand.path).is_null());
    }
    assert_eq!(
        value_at(&tree, &nested_path)["source"]["condition"]["kind"]["value"]["text"],
        "003"
    );
}
#[test]
fn saved_and_result_scopes_retain_snapshot_fields_and_closed_values() {
    let mut catalog = catalog("events");
    let schema = OutputSchema {
        match_units: None,
        unit: Some("children".into()),
        fields: vec![Field {
            name: "promoted".into(),
            kind: FieldKind::Text,
            values: vec!["yes".into(), "no".into()],
            ..Field::default()
        }],
        main_time: None,
    };
    catalog.source_outputs = vec![
        SourceOutput {
            source: OutputSource::Saved {
                name: "named".into(),
                arguments: vec![],
            },
            schema: schema.clone(),
        },
        SourceOutput {
            source: OutputSource::Result {
                reference: "result:r".into(),
                part: ResultPart::Rows,
            },
            schema: schema.clone(),
        },
        SourceOutput {
            source: OutputSource::Result {
                reference: "result:r".into(),
                part: ResultPart::Matches,
            },
            schema: OutputSchema {
                match_units: None,
                fields: vec![field("match_only", FieldKind::Integer)],
                ..schema
            },
        },
    ];
    for source in ["query:named", "result:r"] {
        let bound = checked(
            &format!("{source} | where promoted:YES | sort by promoted"),
            &catalog,
        );
        let scope = &bound.typing().queries[0].source;
        assert_eq!(scope.unit.as_deref(), Some("children"));
        assert_eq!(scope.fields.len(), 1);
        assert_eq!(scope.field("promoted").unwrap().field.values, ["yes", "no"]);
        assert!(matches!(
            scope.field("promoted").unwrap().origin,
            Origin::Output { .. }
        ));
        assert!(Arc::ptr_eq(
            &scope.fields,
            &bound.typing().queries[0].transforms[1].after.fields
        ));
        assert!(parse(&format!("{source} | where cwd:001"), &catalog).is_err());
    }
    let matches = checked("result:r.matches | where match_only:001", &catalog);
    assert!(
        matches.typing().queries[0]
            .source
            .field("promoted")
            .is_none()
    );
    assert_eq!(
        matches.typing().queries[0]
            .source
            .field("match_only")
            .unwrap()
            .field
            .kind,
        FieldKind::Integer
    );
}
#[test]
fn joined_fields_and_nested_group_types_come_from_the_checker() {
    let catalog = catalog("events");
    let bound = checked(
        "events | join near (events | group by cwd) within 1h | where match.distance < 5m | group by match.cwd | count",
        &catalog,
    );
    let scope = &bound.typing().queries[0].transforms[0].after;
    let matched = scope.field("match.cwd").unwrap();
    assert_eq!(matched.field.kind, FieldKind::Text);
    assert!(matches!(&matched.origin, Origin::Matched { input }
        if matches!(&input.origin, Origin::Group { .. })));
    assert_eq!(
        scope.field("match.distance").unwrap().field.kind,
        FieldKind::Duration
    );
    assert_eq!(
        scope.field("match.count").unwrap().field.kind,
        FieldKind::Integer
    );
    let nested = bound.typing().query(&transform(0).field("query")).unwrap();
    assert_eq!(
        nested.transforms[0].after.field("cwd").unwrap().field.kind,
        FieldKind::Text
    );
    let grouped = &bound.typing().queries[0].transforms[2].after;
    assert_eq!(
        grouped.field("match.cwd").unwrap().field.kind,
        FieldKind::Text
    );
}
#[test]
fn named_match_binds_the_actual_inner_output_in_both_catalogs() {
    for (mut catalog, unit, prefix, field_name, kind, distance) in [
        (
            support::sinex(),
            "commands",
            "events | join near (query:chosen) within 5m",
            "exit_code",
            FieldKind::Integer,
            FieldKind::Duration,
        ),
        (
            support::polylogue(),
            "tool_calls",
            "messages where after(query:chosen) within 2 steps",
            "outcome",
            FieldKind::Text,
            FieldKind::Integer,
        ),
    ] {
        let text = format!("{prefix} | fields id, match.{field_name} as selected, match.distance");
        let parsed = parse(&text, &catalog).unwrap();
        assert_eq!(
            bind(&parsed, &catalog).unwrap_err().kind,
            ErrorKind::BadValue
        );
        let source = OutputSource::Saved {
            name: "chosen".into(),
            arguments: vec![],
        };
        let inner = catalog.field(unit, field_name).unwrap().clone();
        catalog.source_outputs.push(SourceOutput {
            source: source.clone(),
            schema: OutputSchema {
                unit: Some(unit.into()),
                fields: vec![inner.clone()],
                ..Default::default()
            },
        });
        let bound = bind(&parsed, &catalog).unwrap();
        assert_eq!(bound, checked(&text, &catalog));
        let output = &bound.typing().queries[0].transforms.last().unwrap().after;
        assert_eq!(output.fields.len(), 3);
        assert_eq!(output.field("id").unwrap().field.kind, FieldKind::Reference);
        assert_eq!(output.field("match.distance").unwrap().field.kind, distance);
        let selected = output.field("selected").unwrap();
        assert_eq!(selected.field.kind, kind);
        assert!(matches!(&selected.origin, Origin::Matched { input }
            if input.field == inner && matches!(&input.origin, Origin::Output { source: actual, field }
                if *actual == source && field == field_name)));
    }
}

#[test]
fn named_match_survives_expansion_before_binding() {
    let catalog = support::sinex();
    let text = "events | join (query:chosen) on id = id | fields id, abs(match.exit_code) as code";
    let mut parsed = parse(text, &catalog).unwrap();
    let TransformKind::Join { query, .. } = &mut parsed.transforms[0].kind else {
        panic!("key join")
    };
    **query = parse("commands | fields id, exit_code", &catalog).unwrap();
    let bound = bind(&parsed, &catalog).unwrap();
    let output = &bound.typing().queries[0].transforms[1].after;
    let code = output.field("code").unwrap();
    assert_eq!(code.field.kind, FieldKind::Integer);
    assert!(matches!(&code.origin, Origin::Function { arguments, .. }
        if matches!(&arguments[0].origin, Origin::Matched { input }
            if matches!(&input.origin, Origin::Catalog { unit, field }
                if unit == "commands" && field == "exit_code"))));
}

#[test]
fn named_match_defers_only_fields_the_inner_can_still_supply() {
    let catalog = catalog("events");
    let prefix = "events | where near(result:kept) within 5m";
    for (suffix, expected) in [
        ("where state:absent", ErrorKind::BadValue),
        ("fields missing", ErrorKind::UnknownField),
        ("fields match.distance + cost", ErrorKind::InvalidQuery),
        ("fields id | fields match.state", ErrorKind::UnknownField),
        ("group by id | fields match.state", ErrorKind::UnknownField),
        ("count | fields match.state", ErrorKind::UnknownField),
        ("fields match.state as s, id as s", ErrorKind::InvalidQuery),
        ("agg covered(cwd, match.when)", ErrorKind::InvalidQuery),
    ] {
        let text = format!("{prefix} | {suffix}");
        assert_eq!(parse(&text, &catalog).unwrap_err().kind, expected, "{text}");
    }
    for text in [
        "events | join near (query:q | fields state as s) within 5m | fields match.state",
        "events | join near (query:q | matches) within 5m | fields match.state",
        "events where NOT near(query:q) within 5m | fields match.state",
        "events where near(query:q) within 5m OR n:1 | fields match.state",
        "events where near(query:q) within 5m AND near(events) within 1h | fields match.state",
        "events where near(query:q) within 5m AND match.state:open",
    ] {
        assert_eq!(
            parse(text, &catalog).unwrap_err().kind,
            ErrorKind::UnknownField,
            "{text}"
        );
    }

    let mut known = catalog.clone();
    known.source_outputs.push(SourceOutput {
        source: OutputSource::Result {
            reference: "result:kept".into(),
            part: ResultPart::Rows,
        },
        schema: OutputSchema {
            fields: vec![
                catalog.field("events", "state").unwrap().clone(),
                field("when", FieldKind::Time),
            ],
            ..Default::default()
        },
    });
    for (suffix, expected) in [
        ("fields match.id", ErrorKind::UnknownField),
        ("where match.state:absent", ErrorKind::BadValue),
        (
            "fields match.state as s | where s:absent",
            ErrorKind::BadValue,
        ),
        ("fields match.state + 1", ErrorKind::InvalidQuery),
        ("agg covered(when, match.state)", ErrorKind::InvalidQuery),
        (
            "group by match.state as s | where s:absent",
            ErrorKind::BadValue,
        ),
    ] {
        let text = format!("{prefix} | {suffix}");
        let parsed = parse(&text, &catalog).unwrap();
        assert_eq!(bind(&parsed, &known).unwrap_err().kind, expected, "{text}");
        assert_eq!(parse(&text, &known).unwrap_err().kind, expected, "{text}");
    }
    let text = format!("{prefix} | where match.state:OPEN | fields match.state");
    let bound = bind(&parse(&text, &catalog).unwrap(), &known).unwrap();
    assert_eq!(bound, checked(&text, &known));
    let TransformKind::Where { condition } = &bound.query().transforms[1].kind else {
        panic!("condition on matched state")
    };
    assert!(
        matches!(&condition.kind, ConditionKind::Match { value, .. } if value == &Value::scalar("open"))
    );
    let text = format!("{prefix} | agg covered(when, match.when) as span");
    let bound = bind(&parse(&text, &catalog).unwrap(), &known).unwrap();
    let output = &bound.typing().queries[0].transforms[1].after;
    assert_eq!(
        output.field("span").unwrap().field.kind,
        FieldKind::Duration
    );
}

#[test]
fn named_match_preserves_partial_types_through_nested_outputs() {
    let mut catalog = catalog("events");
    let nested = "events | join near (events where near(query:q) within 5m) within 1h";
    let projected = format!("{nested} | fields match.match.n as value, state");
    let text = format!("{projected} | union (events | fields n as value, state)");
    let parsed = parse(&text, &catalog).unwrap();
    for text in [
        format!("{nested} | fields match.missing"),
        format!("{projected} | union (events | fields n as other, state)"),
        format!("{projected} | union (events | fields n as value, cwd as state)"),
        format!("{projected} | where state:absent"),
        format!("{projected} | fields match.match.n"),
    ] {
        assert!(parse(&text, &catalog).is_err(), "{text}");
    }
    catalog.source_outputs.push(SourceOutput {
        source: OutputSource::Saved {
            name: "q".into(),
            arguments: vec![],
        },
        schema: OutputSchema {
            fields: vec![field("n", FieldKind::Integer)],
            ..Default::default()
        },
    });
    assert_eq!(bind(&parsed, &catalog).unwrap(), checked(&text, &catalog));
    // A declared JSON column is a real type, even when the product may refine it.
    catalog.source_outputs[0].schema.fields[0].kind = FieldKind::Json;
    assert_eq!(
        bind(&parsed, &catalog).unwrap_err().kind,
        ErrorKind::InvalidQuery
    );
}

#[test]
fn expressions_carry_their_dimension() {
    let catalog = catalog("events");
    let bound = checked(
        "events | fields when - when as span, cost / n as each, elapsed * 2 as twice, n + 1 as next_n",
        &catalog,
    );
    let scope = &bound.typing().queries[0].transforms[0].after;
    for (name, kind) in [
        ("span", FieldKind::Duration),
        ("each", FieldKind::Money),
        ("twice", FieldKind::Duration),
        ("next_n", FieldKind::Integer),
    ] {
        assert_eq!(scope.field(name).unwrap().field.kind, kind, "{name}");
    }
    let tree = serde_json::to_value(bound.query()).unwrap();
    for operand in bound.typing().operands() {
        assert!(
            !value_at(&tree, &operand.path).is_null(),
            "{:?}",
            operand.path
        );
    }
}
#[test]
fn spans_and_presentation_do_not_identify_scope_or_operand_addresses() {
    let catalog = catalog("events");
    let a = checked("events | group by cwd | where cwd:001", &catalog);
    let mut tree = a.query().clone();
    for transform in &mut tree.transforms {
        transform.span = Span {
            start: 999,
            end: 1000,
        };
    }
    let b = bind(&tree, &catalog).unwrap();
    assert_eq!(a.typing(), b.typing());
    assert_eq!(
        query_id(a.query(), &catalog, &BTreeMap::new()).unwrap(),
        query_id(b.query(), &catalog, &BTreeMap::new()).unwrap()
    );
}

#[test]
fn sequence_and_attachment_conditions_keep_each_declared_scope() {
    let mut catalog = catalog("events");
    catalog.units[0].sequence_unit = Some("children".into());
    let bound = checked(
        "events where seq(command:001 -> command:002) with children(command)[command:003]",
        &catalog,
    );
    assert_eq!(bound.typing().operands().count(), 4);
    assert!(
        bound
            .typing()
            .operands()
            .all(|operand| operand.unit == Some("children")
                && operand.result.field.kind == FieldKind::Integer)
    );
    let tree = serde_json::to_value(bound.query()).unwrap();
    for operand in bound.typing().operands() {
        assert!(!value_at(&tree, &operand.path).is_null());
    }
}

#[test]
fn fixed_results_discard_discrete_values_and_min_preserves_them() {
    let catalog = catalog("events");
    let bound = checked(
        "events | group by cwd | agg min(state),max(state),histogram(state),avg(n),sum(n)",
        &catalog,
    );
    let scope = &bound.typing().queries[0].transforms[1].after;
    for name in ["min_state", "max_state"] {
        assert_eq!(scope.field(name).unwrap().field.values, ["open", "closed"]);
    }
    for name in ["histogram_state", "avg_n", "sum_n"] {
        assert!(scope.field(name).unwrap().field.values.is_empty());
    }
}

#[test]
fn both_catalogs_keep_calendar_labels_and_hour_numbers_through_binding() {
    for catalog in [support::polylogue(), support::sinex()] {
        let unit = catalog
            .units
            .iter()
            .find(|unit| unit.main_time.is_some())
            .unwrap();
        let time = unit.main_time.as_ref().unwrap();
        for (function, label, kind) in [
            ("weekday", "mon", FieldKind::Text),
            ("month_day", "09-14", FieldKind::Text),
            ("hour", "10", FieldKind::Integer),
        ] {
            let text = format!(
                "{} | group by {function}({time}) | where {function}:{label}",
                unit.name
            );
            let bound = checked(&text, &catalog);
            let output = bound
                .typing()
                .query(&NodePath::default())
                .unwrap()
                .transforms[0]
                .after
                .field(function)
                .unwrap();
            assert_eq!(output.field.kind, kind, "{text}");
            let TransformKind::Where { condition } = &bound.query().transforms[1].kind else {
                panic!()
            };
            assert!(matches!(&condition.kind, ConditionKind::Match {
                value: Value::Scalar { text, .. }, ..
            } if text == label));
            let rebound = bind(bound.query(), &catalog).unwrap();
            assert_eq!(
                query_id(bound.query(), &catalog, &BTreeMap::new()).unwrap(),
                query_id(rebound.query(), &catalog, &BTreeMap::new()).unwrap()
            );
        }
    }
}

#[test]
fn grouped_row_domain_is_separate_from_native_field_provenance() {
    let c = catalog("events");
    let q = parse(
        "events | group by cwd | agg sum(cost) | fields cwd,sum_cost",
        &c,
    )
    .unwrap();
    let bound = bind(&q, &c).unwrap();
    let root = bound.typing().query(&NodePath::default()).unwrap();
    assert_eq!(root.source.unit.as_deref(), Some("events"));
    for stage in &root.transforms {
        assert!(stage.after.unit.is_none());
    }
    let Origin::Group { input, .. } = &root.transforms[0].after.field("cwd").unwrap().origin else {
        panic!("missing group origin")
    };
    assert!(matches!(&input.origin,Origin::Catalog {unit,field} if unit=="events"&&field=="cwd"));
    let q = parse("events | group by cwd | events", &c).unwrap();
    let bound = bind(&q, &c).unwrap();
    assert_eq!(
        bound
            .typing()
            .query(&NodePath::default())
            .unwrap()
            .transforms[1]
            .after
            .unit
            .as_deref(),
        Some("events")
    );
}

#[test]
fn matches_parent_fields_preserve_only_actual_outer_types_and_origins() {
    for declares_id in [true, false] {
        let mut catalog = catalog("parents");
        if !declares_id {
            catalog.units[0].fields.retain(|field| field.name != "id");
        }
        let bound = checked("parents where exists children() | matches", &catalog);
        let scope = &bound.typing().queries[0].transforms[0].after;
        let parent = scope.field("parent.cwd").unwrap();
        assert_eq!(parent.field.kind, FieldKind::Text);
        assert!(
            matches!(&parent.origin,Origin::Catalog {unit,field} if unit=="parents" && field=="cwd")
        );
        assert_eq!(scope.field("parent.id").is_some(), declares_id);
        assert_eq!(
            parse(
                "parents where exists children() | matches | fields parent.id",
                &catalog
            )
            .is_ok(),
            declares_id
        );
        assert_eq!(
            scope.field("parent.cost").unwrap().field.kind,
            FieldKind::Money
        );
    }
    let catalog = catalog("parents");
    let projected = checked(
        "parents | fields cwd | where exists children() | matches",
        &catalog,
    );
    let transform = &projected.typing().queries[0].transforms[2];
    for absent in ["parent.id", "parent.n", "parent.cost", "parent.count"] {
        assert!(transform.after.field(absent).is_none(), "{absent}");
    }
    let before = transform.before.field("cwd").unwrap();
    let parent = transform.after.field("parent.cwd").unwrap();
    let mut expected = before.field.clone();
    expected.name = "parent.cwd".into();
    assert_eq!(parent.field, expected);
    assert_eq!(parent.origin, before.origin);
}

#[test]
fn projected_aliases_keep_match_patterns_and_actual_parent_lineage() {
    let catalog = catalog("parents");
    let bound = checked(
        "parents where exists children() | fields id as source, cwd as location | matches",
        &catalog,
    );
    let stages = &bound.typing().queries[0].transforms;
    assert_eq!(stages[0].after.match_units, Some(vec!["children".into()]));
    let matched = &stages[1].after;
    let parent = matched.field("parent.source").unwrap();
    assert_eq!(parent.field.kind, FieldKind::Reference);
    assert!(matches!(&parent.origin, Origin::Catalog { unit, field }
        if unit == "parents" && field == "id"));
    assert_eq!(
        matched.field("parent.location").unwrap().field.kind,
        FieldKind::Text
    );
    assert!(matched.field("parent.id").is_none());
    assert!(matched.field("parent.cwd").is_none());
    assert_eq!(
        matched.field("step.command").unwrap().field.kind,
        FieldKind::Integer
    );
    let text = "parents where exists children() | fields id as source | matches | fields parent.source, step.command";
    checked(text, &catalog);
}

#[test]
fn sequence_patterns_survive_parent_projection() {
    let catalog = support::polylogue();
    let bound = checked(
        "sessions where seq(tool:bash -> tool:read) | fields id as source | matches",
        &catalog,
    );
    let matched = &bound.typing().queries[0].transforms[1].after;
    assert!(matched.field("parent.source").is_some());
    assert!(matched.field("parent.id").is_none());
    assert!(matched.field("step.tool").is_some());
}

#[test]
fn written_operands_keep_their_order_paths_and_types_across_aliases() {
    let catalog = catalog("events");
    let bound = checked(
        "events | fields abs(cost + 2) / n as share, payload.key + 1 as value | fields share + 1 as next",
        &catalog,
    );
    assert_eq!(
        query_id(bound.query(), &catalog, &BTreeMap::new())
            .unwrap()
            .to_string(),
        "a501c982f62c9a5ab3695b37aedc29a23647cd563e90256984bc365a1cace200",
    );
    let (_, typing) = bound.into_parts();
    let column = |step, i| {
        transform(step)
            .field("columns")
            .index(i)
            .field("expression")
    };
    let share = column(0, 0);
    let input = share.field("left").field("arguments").index(0);
    let expected = [
        (share.clone(), "abs_over_n", FieldKind::Money),
        (share.field("left"), "abs", FieldKind::Money),
        (input.clone(), "cost_plus_2", FieldKind::Money),
        (input.field("left"), "cost", FieldKind::Money),
        (share.field("right"), "n", FieldKind::Integer),
        (column(0, 1), "payload_key_plus_1", FieldKind::Json),
        (column(0, 1).field("left"), "payload.key", FieldKind::Json),
        (column(1, 0), "share_plus_1", FieldKind::Money),
        (column(1, 0).field("left"), "share", FieldKind::Money),
    ];
    let mut operands = typing.operands();
    for (path, name, kind) in expected {
        let operand = operands.next().unwrap();
        assert_eq!(operand.path, path);
        assert_eq!(operand.unit, Some("events"));
        assert_eq!(operand.result.field.name, name);
        assert_eq!(operand.result.field.kind, kind);
        assert_eq!(typing.operand(&path), Ok(Some(operand)));
    }
    assert!(operands.next().is_none());
    // Literals are part of lineage. A field's own lineage is not syntax
    // written at its use site.
    let sum = typing.operand(&input).unwrap().unwrap();
    assert!(
        matches!(&sum.result.origin, Origin::Function { name, arguments, rule: TypeRule::Fixed }
        if name == "+" && arguments[1].field.kind == FieldKind::Integer
        && matches!(&arguments[0].origin, Origin::Catalog { field, .. } if field == "cost"))
    );
    assert!(typing.operand(&input.field("right")).is_err());
    let alias = column(1, 0).field("left");
    assert_eq!(
        typing.operand(&alias).unwrap().unwrap().result.origin,
        typing.operand(&share).unwrap().unwrap().result.origin
    );
    assert!(typing.operand(&alias.field("left")).is_err());
}

#[test]
fn arithmetic_refusals_preserve_operator_and_enclosing_span_positions() {
    let mut catalog = catalog("events");
    let bad = "events | fields cost + n * 2 as total";
    let error = parse(bad, &catalog).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidQuery);
    assert_eq!(error.message, "`+` cannot combine money and a number");
    assert_eq!((error.position, error.length), (bad.find('+').unwrap(), 1));

    let query = parse("events | fields cost + cost * 2 as total", &catalog).unwrap();
    catalog.units[0]
        .fields
        .iter_mut()
        .find(|f| f.name == "cost")
        .unwrap()
        .kind = FieldKind::Time;
    let error = bind(&query, &catalog).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidQuery);
    assert_eq!(error.message, "`*` cannot combine a time and a number");
    assert_eq!(
        (error.position, error.length),
        (query.transforms[0].span.start, 1)
    );
    assert_eq!(error.suggestion, None);
}

#[test]
fn visible_fields_keep_first_declarations_and_matched_overrides() {
    let mut catalog = catalog("events");
    catalog.units[0].fields.extend([
        field("id", FieldKind::Text),
        field("match.command", FieldKind::Bool),
    ]);
    let bound = checked("events | join near (children) within 1h", &catalog);
    let scopes = &bound.typing().queries[0];
    assert_eq!(
        scopes.source.field("id").unwrap().field.kind,
        FieldKind::Reference
    );
    let after = &scopes.transforms[0].after;
    assert!(
        after
            .fields
            .windows(2)
            .all(|w| w[0].field.name < w[1].field.name)
    );
    let command = after.field("match.command").unwrap();
    assert_eq!(command.field.kind, FieldKind::Integer);
    assert!(matches!(&command.origin, Origin::Matched { input }
        if matches!(&input.origin, Origin::Catalog { unit, field } if unit == "children" && field == "command")));
}
