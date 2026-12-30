//! Nesting is bounded by memory, not by the thread's stack: every walk over
//! the tree grows its stack as it goes. These run on a thread whose own
//! stack could not hold a few dozen parser levels.
use crate::support;
use proptest::prelude::*;
use query_language::{bind::bind, format::format_query, identity::normal_form, parse::parse};

const SMALL_STACK: usize = 64 * 1024;
const DEPTH: usize = 1000;

fn on_small_stack(work: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(work)
        .unwrap()
        .join()
        .unwrap();
}

/// Everything a product does with a parsed query, none of which may run out
/// of stack. Refusals are fine; crashes are not.
fn exercise(text: &str) {
    let catalog = support::polylogue();
    let Ok(query) = parse(text, &catalog) else {
        return;
    };
    let copy = query.clone();
    assert_eq!(copy, query);
    drop(format!("{query:?}"));
    drop(serde_json::to_string(&query).unwrap());
    // Binding may reject arbitrary terms. Exercise destruction of both outcomes on this stack.
    bind(&query, &catalog).ok();
    if let Ok(rendered) = format_query(&query, &catalog) {
        parse(&rendered, &catalog).expect("formatted query must parse");
    }
    // The normal form is a JSON tree as deep as the query: drop it a level
    // at a time.
    if let Ok(form) = normal_form(&query, &catalog) {
        query_language::depth::json::drop(form);
    }
}

fn repeat(prefix: &str, middle: &str, suffix: &str) -> String {
    format!("{}{middle}{}", prefix.repeat(DEPTH), suffix.repeat(DEPTH))
}

#[test]
fn deep_nesting_parses_and_walks_on_a_small_stack() {
    let texts = [
        repeat("(", "\"x\"", ")"),
        repeat("NOT ", "\"x\"", ""),
        repeat("-", "\"x\"", ""),
        repeat("\"x\" OR NOT (\"y\" AND (", "\"z\"", "))"),
        repeat("origin:(", "a", ")"),
        format!("words > 1{}", " + 1".repeat(DEPTH)),
        repeat("exists(messages where ", "\"x\"", ")"),
        format!(
            "sessions | agg share({})",
            repeat("NOT (", "words > 1", ")")
        ),
    ];
    on_small_stack(move || {
        for text in &texts {
            exercise(text);
        }
    });
}

/// Groups of one kind inside each other are one group, whichever way they
/// nest, and a group between them that is reduced to one condition joins
/// them. A group of the other kind stays.
#[test]
fn nested_groups_of_one_kind_have_the_identity_of_one_group() {
    let catalog = support::polylogue();
    let form = |text: &str| normal_form(&parse(text, &catalog).unwrap(), &catalog).unwrap();
    let all: Vec<_> = (0..300).map(|n| format!("words > {}", n % 250)).collect();
    for op in [" AND ", " OR "] {
        let flat = form(&all.join(op));
        let (last, before) = all.split_last().unwrap();
        let right = before
            .iter()
            .rfold(last.clone(), |inner, one| format!("({one}{op}{inner})"));
        let left = all[1..]
            .iter()
            .fold(all[0].clone(), |inner, one| format!("({inner}{op}{one})"));
        assert_eq!(form(&right), flat);
        assert_eq!(form(&left), flat);
    }
    let twice = "(words > 1 AND words > 1)";
    assert_eq!(
        form(&format!("words > 2 OR ({twice} OR words > 3)")),
        form("words > 1 OR words > 2 OR words > 3")
    );
    assert_eq!(
        form("words > 3 OR ((words > 1 OR words > 2) AND (words > 1 OR words > 2))"),
        form("words > 1 OR words > 2 OR words > 3")
    );
    assert_ne!(
        form("words > 1 OR (words > 2 AND words > 3)"),
        form("words > 1 OR words > 2 OR words > 3")
    );
}

#[test]
fn a_set_inside_a_set_adds_its_values() {
    let catalog = support::polylogue();
    let nested = parse("origin:(a|(b|(c)))", &catalog).unwrap();
    let flat = parse("origin:(a|b|c)", &catalog).unwrap();
    assert_eq!(
        normal_form(&nested, &catalog).unwrap(),
        normal_form(&flat, &catalog).unwrap()
    );
}

const TOKENS: &[&str] = &[
    "NOT ",
    "-",
    "(",
    ")",
    " OR ",
    " AND ",
    "\"x\"",
    "origin:",
    "(a|b)",
    "a",
    "words",
    " > ",
    "1",
    " + ",
    " * ",
    " | sort by words",
    " | limit 3",
    "messages",
    " where ",
    "exists(",
    "count(",
    "since:7d",
    "repo:x",
    "|",
    ",",
    "similar:\"y\"",
    " in (",
    "sessions",
];

proptest! {
    /// Random token sequences, many of them deeply nested or malformed: the
    /// whole pipeline answers or refuses, and never crashes.
    #[test]
    fn any_token_sequence_parses_or_refuses(picks in proptest::collection::vec(0..TOKENS.len(), 0..400)) {
        let text: String = picks.into_iter().map(|i| TOKENS[i]).collect();
        on_small_stack(move || exercise(&text));
    }
}

#[test]
fn deep_arithmetic_keeps_its_lineage_and_identity_on_a_small_stack() {
    use query_language::{
        catalog::FieldKind,
        identity::query_id,
        scope::{NodePath, Origin, PathElement},
    };
    let catalog = support::sinex();
    on_small_stack(move || {
        for terms in [300, 1000] {
            let text = format!(
                "commands | fields {}exit_code as total",
                "exit_code + ".repeat(terms - 1)
            );
            let query = parse(&text, &catalog).unwrap();
            let bound = bind(&query, &catalog).unwrap();
            assert_eq!(bound.clone(), bound);
            let (tree, typing) = bound.into_parts();
            assert_eq!(tree, query);
            let id = query_id(&tree, &catalog, &Default::default()).unwrap();
            let rendered = format_query(&tree, &catalog).unwrap();
            let reparsed = parse(&rendered, &catalog).unwrap();
            assert_eq!(
                query_id(&reparsed, &catalog, &Default::default()).unwrap(),
                id
            );
            let mut path = NodePath::default()
                .field("transforms")
                .index(0)
                .field("kind")
                .field("columns")
                .index(0)
                .field("expression");
            let root = typing.operand(&path).unwrap().unwrap();
            assert_eq!(root.result.field.kind, FieldKind::Integer);
            assert_eq!(
                root.result.field.name,
                format!("{}exit_code", "exit_code_plus_".repeat(terms - 1))
            );
            assert_eq!(
                &root.result.origin,
                &typing.queries[0].transforms[0]
                    .after
                    .field("total")
                    .unwrap()
                    .origin
            );
            let prefix = typing.operand(&path.field("left")).unwrap().unwrap();
            assert!(prefix.result.field.name.is_empty());
            assert_eq!(prefix.result.field.kind, FieldKind::Integer);
            path.0
                .extend((1..terms).map(|_| PathElement::Field("left".into())));
            let first = typing.operand(&path).unwrap().unwrap();
            assert!(
                matches!(&first.result.origin, Origin::Catalog { unit, field }
                if unit == "commands" && field == "exit_code")
            );
            assert_eq!(typing.operands().count(), 2 * terms - 1);
        }
    });
}

#[test]
fn repeated_projections_keep_all_inputs_without_unfolding_them() {
    use query_language::scope::{Origin, TypeRule};
    on_small_stack(|| {
        for (catalog, unit, name) in [
            (support::polylogue(), "sessions", "words"),
            (support::sinex(), "commands", "exit_code"),
        ] {
            let text = format!(
                "{unit} | fields {name} as n{}",
                " | fields case_eq(n,n,n) as n".repeat(DEPTH)
            );
            let query = parse(&text, &catalog).unwrap();
            let bound = bind(&query, &catalog).unwrap();
            assert_eq!(bound, bind(&query, &catalog).unwrap());
            assert_eq!(bound.typing().operands().count(), 1 + DEPTH * 4);
            let last = bound.typing().queries[0].transforms[DEPTH]
                .after
                .field("n")
                .unwrap()
                .clone();
            drop(bound);
            // Only the first comparison changes. The selected value and all
            // outer calls have identical types, names and input rules.
            let other = text.replacen("case_eq(n,n,n)", "case_eq(n,1,n)", 1);
            let changed = bind(&parse(&other, &catalog).unwrap(), &catalog).unwrap();
            let different = changed.typing().queries[0].transforms[DEPTH]
                .after
                .field("n")
                .unwrap();
            assert_eq!(last.field, different.field);
            assert_ne!(&last, different);
            let mut info = &last;
            for _ in 0..DEPTH {
                let Origin::Function {
                    name,
                    arguments,
                    rule: TypeRule::Input(2),
                } = &info.origin
                else {
                    panic!("expected conditional")
                };
                assert_eq!(name, "case_eq");
                let [a, b, c] = arguments.as_slice() else {
                    panic!("expected three inputs")
                };
                assert!(std::ptr::eq(&**a, &**b) && std::ptr::eq(&**b, &**c));
                info = c;
            }
            assert!(
                matches!(&info.origin, Origin::Catalog { unit: u, field } if u == unit && field == name)
            );
        }
    });
}

#[test]
fn structured_ast_input_stack_safe() {
    on_small_stack(|| {
        let catalog = support::polylogue();
        let query = parse(&repeat("NOT ", "words > 1", ""), &catalog).unwrap();
        let bytes = serde_json::to_vec(&query).unwrap();
        let decoded: query_language::ast::Query = query_language::depth::decode(&bytes).unwrap();
        assert_eq!(decoded, query);
        let mut trailing = bytes;
        trailing.push(b'x');
        assert!(query_language::depth::decode::<query_language::ast::Query>(&trailing).is_err());
    });
}

#[test]
#[ignore = "run alone with --nocapture for parser scaling and typing peak RSS"]
fn nesting_cost() {
    let catalog = support::sinex();
    for depth in [10_000, 20_000] {
        let text = format!("{}exit_code = 0{}", "(".repeat(depth), ")".repeat(depth));
        let text = format!("commands where {text}");
        let mut times = Vec::new();
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let query = parse(&text, &catalog).unwrap();
            times.push(start.elapsed());
            std::hint::black_box(query);
        }
        times.sort();
        eprintln!("parentheses {depth} median {:?}", times[2]);
    }
    for depth in [25_000, 50_000, 100_000] {
        let text = format!(
            "commands | fields {}exit_code as total",
            "exit_code + ".repeat(depth)
        );
        let query = parse(&text, &catalog).unwrap();
        let bound = bind(&query, &catalog).unwrap();
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        eprintln!(
            "typed {depth} {}",
            status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .unwrap()
        );
        std::hint::black_box(bound);
    }
}

#[test]
fn same_operator_groups_preserve_the_outer_span_and_written_terms() {
    use query_language::ast::{ConditionKind, Source};
    for op in ["AND", "OR"] {
        let opposite = if op == "AND" { "OR" } else { "AND" };
        let mixed = format!("(words > 3 {opposite} words > 4)");
        let text = format!(
            "((words > 1 {op} words > 2) {op} ({mixed} {op} NOT (words > 5 {op} words > 6)))"
        );
        let query = parse(&text, &support::polylogue()).unwrap();
        let Source::Unit {
            condition: Some(group),
            ..
        } = &query.source
        else {
            panic!("expected a condition")
        };
        assert_eq!(&text[group.span.start..group.span.end], text);
        let terms = match &group.kind {
            ConditionKind::And { conditions } if op == "AND" => conditions,
            ConditionKind::Or { conditions } if op == "OR" => conditions,
            _ => panic!("wrong group"),
        };
        let written: Vec<_> = terms
            .iter()
            .map(|term| &text[term.span.start..term.span.end])
            .collect();
        let negated = format!("NOT (words > 5 {op} words > 6)");
        assert_eq!(written, ["words > 1", "words > 2", &mixed, &negated]);
    }
}
