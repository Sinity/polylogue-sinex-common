use crate::support;
use query_language::ast::Expression;
use query_language::conformance::{Dataset, ReferenceEvaluator, Row, Scalar};

#[test]
fn star_patterns_preserve_literal_case_unicode_and_sql_metacharacters() {
    for (text, pattern, expected) in [
        ("", "", true),
        ("x", "", false),
        ("", "*", true),
        ("terminal.focus", "terminal.*", true),
        ("Terminal.focus", "terminal.*", false),
        ("terminal.focus", "terminal", false),
        ("a💡中b", "a*中b", true),
        ("a💡中b", "a*中", false),
        ("abac", "*ab*ac", true),
        ("abac", "*ac*ab", false),
        ("ab", "**a***b**", true),
        ("ab", "a*a*b", false),
        ("x%_\\y", "*%_\\*", true),
        ("x12y", "*%_\\*", false),
        ("a?b", "a?b", true),
        ("acb", "a?b", false),
    ] {
        assert_eq!(
            query_language::glob::matches(text, pattern),
            expected,
            "{text:?} {pattern:?}"
        );
    }
}

#[test]
fn glob_is_a_bound_boolean_expression_and_missing_inputs_stay_unknown() {
    let catalog = support::sinex();
    let query =
        query_language::parse::parse("events where GLOB(source, \"terminal.*\") = true", &catalog)
            .unwrap();
    let bound = query_language::bind::bind(&query, &catalog).unwrap();
    let formatted = query_language::format::format_query(bound.query(), &catalog).unwrap();
    assert!(
        formatted.contains("glob(source, \"terminal.*\")"),
        "{formatted}"
    );
    for text in [
        "events | fields glob(1, \"*\")",
        "events | fields glob(source)",
    ] {
        assert!(
            query_language::parse::parse(text, &catalog).is_err(),
            "{text}"
        );
    }
    let rows = Dataset::from([(
        "events".into(),
        vec![
            Row::new("yes").with("source", "terminal.focus"),
            Row::new("case").with("source", "Terminal.focus"),
            Row::new("missing"),
        ],
    )]);
    let answer = ReferenceEvaluator::new(&rows).execute(&query).unwrap();
    assert_eq!(
        answer
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["yes"]
    );
    let data = Dataset::new();
    let evaluator = ReferenceEvaluator::new(&data);
    let expression = Expression::Function {
        name: "glob".into(),
        arguments: vec![Expression::field("text"), Expression::field("pattern")],
    };
    for (row, expected) in [
        (
            Row::new("yes")
                .with("text", "A%_\\中")
                .with("pattern", "A*中"),
            Scalar::Bool(true),
        ),
        (
            Row::new("case")
                .with("text", "a%_\\中")
                .with("pattern", "A*中"),
            Scalar::Bool(false),
        ),
        (
            Row::new("unknown-text").with("pattern", "*"),
            Scalar::Unknown,
        ),
        (
            Row::new("unknown-pattern").with("text", "a"),
            Scalar::Unknown,
        ),
    ] {
        assert_eq!(evaluator.expression(&row, &expression).unwrap(), expected);
    }
    assert!(
        evaluator
            .expression(
                &Row::new("bad").with("text", 1.).with("pattern", "*"),
                &expression
            )
            .is_err()
    );
}

#[test]
fn ambiguous_matches_offer_a_complete_runnable_query() {
    use query_language::{bind::bind, parse::parse};
    let mut catalog = support::sinex();
    let events = catalog
        .units
        .iter_mut()
        .find(|u| u.name == "events")
        .unwrap();
    for field in &mut events.fields {
        if matches!(field.name.as_str(), "source" | "host") {
            field.kind = query_language::catalog::FieldKind::Exact;
        }
    }
    for (input, expected) in [
        (
            "commands where command:RUN*",
            r#"commands where command ~ "RUN""#,
        ),
        (
            "commands where NOT command:*RUN",
            r#"commands where NOT command ~ "RUN""#,
        ),
        (
            "commands where -command:*RUN*",
            r#"commands where -command ~ "RUN""#,
        ),
        (
            "commands where command:(one|*two*)",
            r#"commands where (command:one OR command ~ "two")"#,
        ),
        (
            "events where source:terminal.* | count",
            r#"events where source ^ "terminal." | count"#,
        ),
        (
            "events where source:a*b AND host:tree*",
            r#"events where glob(source, "a*b") = true AND host ^ "tree""#,
        ),
        (
            "commands where cwd:/src/tid*",
            r#"commands where glob(cwd, "/src/tid*") = true"#,
        ),
        (
            "events where source:(one|two*)",
            r#"events where (source:one OR source ^ "two")"#,
        ),
    ] {
        let refusal = parse(input, &catalog).unwrap_err();
        assert_eq!(refusal.suggestion.as_deref(), Some(expected), "{input}");
        bind(&parse(expected, &catalog).unwrap(), &catalog).unwrap();
    }
    for text in [
        "events where source:*",
        r#"events where source:"a*""#,
        "events where source = a*",
        "deploy*",
    ] {
        parse(text, &catalog).unwrap_or_else(|e| panic!("{text}: {e}"));
    }
}

#[test]
fn the_catalog_distinguishes_patterns_literals_and_typed_values() {
    use query_language::{
        catalog::{FieldKind::*, Pattern},
        parse::parse,
    };
    let mut catalog = support::sinex();
    let unit = catalog
        .units
        .iter()
        .position(|u| u.name == "events")
        .unwrap();
    let field = catalog.units[unit]
        .fields
        .iter()
        .position(|f| f.name == "source")
        .unwrap();
    let glob = r#"events where glob(source, "pre*") = true"#;
    let contains = r#"events where source ~ "pre""#;
    for (kind, expected) in [
        (Text, Err(Some(contains))),
        (Substring, Err(Some(contains))),
        (Exact, Err(Some(r#"events where source ^ "pre""#))),
        (Subtree, Err(Some(glob))),
        (Words, Err(Some(contains))),
        (Reference, Err(Some(glob))),
        (Json, Err(Some(glob))),
        (List(Box::new(Subtree)), Err(None)),
        (Integer, Err(None)),
        (Number, Err(None)),
        (Bool, Err(None)),
        (Time, Ok(())),
        (Duration, Ok(())),
        (Money, Ok(())),
    ] {
        catalog.units[unit].fields[field].kind = kind.clone();
        let result = parse("events where source:pre*", &catalog);
        assert_eq!(
            result
                .as_ref()
                .map(|_| ())
                .map_err(|e| e.suggestion.as_deref()),
            expected,
            "{kind:?}"
        );
        if let Err(Some(query)) = expected {
            let hint = result.unwrap_err().hint.unwrap();
            assert!(hint.contains(r#"source:"pre*""#));
            assert_eq!(hint.contains("case and position"), query != contains);
        }
    }
    let mut suggestion = |pattern| {
        catalog.units[unit].fields[field].kind = Text;
        catalog.units[unit].fields[field].pattern = pattern;
        let text = "events where source:pre*";
        let error = parse(text, &catalog).unwrap_err();
        assert!(error.hint.unwrap().contains(r#"source:"pre*""#));
        error.suggestion
    };
    assert_eq!(suggestion(Pattern::LiteralOnly), None);
    assert_eq!(
        suggestion(Pattern::Exists("commands".into())).as_deref(),
        Some(r#"events where exists commands(source ~ "pre")"#)
    );
}
