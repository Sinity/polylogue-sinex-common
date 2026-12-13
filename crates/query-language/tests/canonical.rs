//! Canonical form: formatting puts a tree in one order, so texts that
//! differ only in the order or repetition of AND/OR operands and set values
//! format alike, the canonical text is its own canonical text, and a tree
//! canonicalized in place is the tree its canonical text parses to.
use crate::support;
use proptest::prelude::*;
use query_language::{
    ast::Query, catalog::Catalog, format::canonicalize, format::format_query, parse::parse,
};

#[test]
fn a_bound_query_displays_in_canonical_order() {
    let catalog = support::polylogue();
    let query = parse("sessions where title:b title:a", &catalog).unwrap();
    let bound = query_language::bind::bind(&query, &catalog).unwrap();
    assert_eq!(
        query_language::format::render_bound_query(&bound, &catalog).unwrap(),
        r#"sessions where (title:"a" AND title:"b")"#
    );
}

fn canonical(text: &str, catalog: &Catalog) -> String {
    format_query(&parse(text, catalog).unwrap(), catalog).unwrap()
}

/// Expected canonical texts written from the rule in `format::canonicalize`:
/// operands and set values sorted by their text, a repeat dropped under AND
/// unless it bears an order relation, kept under OR, a group of one operand
/// written as that operand, every value quoted.
#[test]
fn texts_format_to_their_written_canonical_forms() {
    let polylogue = support::polylogue();
    for (text, expected) in [
        ("tag:old origin:demo", r#"(origin:"demo" AND tag:"old")"#),
        ("NOT tag:old tag:old", r#"(NOT (tag:"old") AND tag:"old")"#),
        (r#"title:Unknown title:"Unknown""#, r#"title:"Unknown""#),
        ("kind:* kind:*", "kind:*"),
        (
            "origin:demo (title:demo title:demo)",
            r#"(origin:"demo" AND title:"demo")"#,
        ),
        (
            "messages where role:user | join near (tool_calls where tool:b tool:a) within 2 steps",
            r#"messages where role:"user" | join near (tool_calls where (tool:"a" AND tool:"b")) within 2 steps"#,
        ),
        (
            "origin:(b|a|a) tag:old",
            r#"(origin:("a"|"b") AND tag:"old")"#,
        ),
        (
            "cost >= 2.90usd OR cost >= 2.90usd",
            r#"(cost >= "2.90usd" OR cost >= "2.90usd")"#,
        ),
        ("refactor* origin:demo", r#"(origin:"demo" AND refactor*)"#),
        (
            "tool_calls where outcome:(error|ok|error) | where tool:(Edit|Bash)",
            r#"tool_calls where outcome:("error"|"ok") | where tool:("Bash"|"Edit")"#,
        ),
        (
            "sessions | union (title:b origin:a) | except (origin:c OR origin:b)",
            r#"sessions | union ((origin:"a" AND title:"b")) | except ((origin:"b" OR origin:"c"))"#,
        ),
        (
            "id in (messages where role:(user|assistant) role:user | group by session)",
            r#"id in (messages where (role:"user" AND role:("assistant"|"user")) | group by session)"#,
        ),
        (
            "seq(tool:Edit tool:Bash -> [next] outcome:error) | matches",
            r#"seq((tool:"Bash" AND tool:"Edit") -> [next] outcome:"error") | matches"#,
        ),
        (
            "origin:demo with messages(id,role)[role:assistant origin:x,last:2]",
            r#"origin:"demo" with messages(id, role)[(origin:"x" AND role:"assistant"), last:2]"#,
        ),
    ] {
        assert_eq!(canonical(text, &polylogue), expected, "{text}");
    }
    let sinex = support::sinex();
    for (text, expected) in [
        (
            "NOT material:known event_type:(command.imported|command.executed|command.imported)",
            r#"(NOT (material:known) AND event_type:("command.executed"|"command.imported"))"#,
        ),
        (
            "before(commands) within 1m before(commands) within 1m",
            r#"(before(commands) within "1m" AND before(commands) within "1m")"#,
        ),
        (
            "commands where exit_code != 0 cwd ^ /src/b cwd ^ /src/a | sort by when desc",
            r#"commands where (cwd ^ "/src/a" AND cwd ^ "/src/b" AND exit_code != "0") | sort by when desc"#,
        ),
        (
            "events | join near (commands where exit_code != 0 exit_code != 1) within 5m at end",
            r#"events | join near (commands where (exit_code != "0" AND exit_code != "1")) within "5m" at end"#,
        ),
        (
            "events where source:(b|a) | group by day(when),source | count | where count > 0",
            r#"events where source:("a"|"b") | group by day(when), source | agg count | where count > "0""#,
        ),
    ] {
        assert_eq!(canonical(text, &sinex), expected, "{text}");
    }
}

const POLYLOGUE_ATOMS: &[&str] = &[
    "origin:demo",
    "tag:old",
    "title:demo",
    "title:Unknown",
    "title:\"Unknown\"",
    "kind:*",
    "origin:(b|a|a)",
    "cost >= 2.90usd",
    "exists tool_calls(outcome:error)",
    "count(tool_calls where outcome:error) >= 3",
    "after(tool_calls where outcome:ok) within 1h",
];

const SINEX_ATOMS: &[&str] = &[
    "exit_code != 0",
    "cwd ^ /src/demo",
    "event_type:(command.imported|command.executed|command.imported)",
    "NOT material:known",
    "hour(when) >= 1",
    "before(commands) within 1m",
    "during(intervals)",
];

/// Condition texts over `atoms`: atoms joined by AND and OR, negated and
/// grouped, nested a few levels.
fn condition(atoms: &'static [&'static str]) -> impl Strategy<Value = String> {
    let leaf = proptest::sample::select(atoms).prop_map(str::to_owned);
    leaf.prop_recursive(3, 12, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a} {b}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a} OR {b})")),
            inner.clone().prop_map(|a| format!("NOT ({a})")),
            inner.prop_map(|a| format!("({a})")),
        ]
    })
}

fn product() -> impl Strategy<Value = (bool, String, String)> {
    prop_oneof![
        (condition(POLYLOGUE_ATOMS), condition(POLYLOGUE_ATOMS)).prop_map(|(a, b)| (true, a, b)),
        (condition(SINEX_ATOMS), condition(SINEX_ATOMS)).prop_map(|(a, b)| (false, a, b)),
    ]
}

/// The tree without where each node was written.
fn tree(query: &Query) -> serde_json::Value {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("span");
                map.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(query).unwrap();
    strip(&mut value);
    value
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn canonical_form_is_one_text_per_meaning((polylogue, a, b) in product()) {
        let catalog = if polylogue { support::polylogue() } else { support::sinex() };
        let unit = if polylogue { "sessions" } else { "commands" };
        let canonical = |text: String| canonical(&format!("{unit} where {text}"), &catalog);
        let mut query = parse(&format!("{unit} where {a} {b}"), &catalog).unwrap();
        let formatted = format_query(&query, &catalog).unwrap();
        // The canonical text is its own canonical text.
        let reparsed = parse(&formatted, &catalog).unwrap();
        prop_assert_eq!(&format_query(&reparsed, &catalog).unwrap(), &formatted);
        // Canonicalizing in place gives the tree the canonical text parses
        // to, and formats as it does.
        let parsed = query.clone();
        canonicalize(&mut query, &catalog).unwrap();
        prop_assert_eq!(tree(&query), tree(&reparsed));
        // A query's identity does not depend on canonical order.
        let id = |query: &Query| {
            query_language::identity::query_id(query, &catalog, &Default::default()).unwrap()
        };
        prop_assert_eq!(id(&query), id(&parsed));
        prop_assert_eq!(
            format_query(&query, &catalog).unwrap(),
            format_query(&reparsed, &catalog).unwrap()
        );
        // Operand order does not matter under AND or OR.
        prop_assert_eq!(canonical(format!("{b} {a}")), formatted);
        prop_assert_eq!(canonical(format!("({b} OR {a})")), canonical(format!("({a} OR {b})")));
    }
}
