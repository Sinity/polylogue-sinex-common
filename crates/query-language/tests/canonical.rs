//! A tree canonicalized in place is the tree its canonical text parses to,
//! and formatting is unchanged by canonicalizing first.
use crate::support;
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

/// Conditions with repeats, reorderings, negations, nested groups and
/// sets out of order, combined from each product's atoms.
fn combined(atoms: &[&str], whole: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for a in atoms {
        for b in atoms {
            out.push(format!("{a} {b}"));
            out.push(format!("{a} OR {b}"));
            out.push(format!("NOT {a} {b}"));
            out.push(format!("({b} OR {a}) {a}"));
            out.push(format!("{b} ({a} {b} OR NOT ({a} OR {a}))"));
        }
    }
    out.extend(whole.iter().map(|text| (*text).to_owned()));
    out
}

fn polylogue_corpus() -> Vec<String> {
    let atoms = [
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
        "after(tool_calls where outcome:ok) within 2 steps",
        "refactor*",
    ];
    combined(
        &atoms,
        &[
            "tool_calls where outcome:(error|ok|error) | where tool:(Edit|Bash)",
            "sessions | union (title:b origin:a) | except (origin:c OR origin:b)",
            "messages where role:user | join near (tool_calls where tool:b tool:a) within 2 steps",
            "id in (messages where role:(user|assistant) role:user | group by session)",
            "seq(tool:Edit tool:Bash -> [next] outcome:error) | matches",
            "origin:demo with messages(id,role)[role:assistant origin:x,last:2]",
        ],
    )
}

fn sinex_corpus() -> Vec<String> {
    let atoms = [
        "exit_code != 0",
        "cwd ^ /src/demo",
        "event_type:(command.imported|command.executed|command.imported)",
        "NOT material:known",
        "hour(when) >= 1",
        "before(commands) within 1m",
        "during(intervals)",
    ];
    combined(
        &atoms,
        &[
            "commands where exit_code != 0 cwd ^ /src/b cwd ^ /src/a | sort by when desc",
            "events | join near (commands where exit_code != 0 exit_code != 1) within 5m at end",
            "events where source:(b|a) | group by day(when),source | count | where count > 0",
        ],
    )
}

/// Each product's catalog with its corpus, parsed.
fn texts() -> Vec<(Catalog, String, Query)> {
    let mut out = Vec::new();
    for (catalog, corpus) in [
        (support::polylogue(), polylogue_corpus()),
        (support::sinex(), sinex_corpus()),
    ] {
        for text in corpus {
            if let Ok(query) = parse(&text, &catalog) {
                out.push((catalog.clone(), text, query));
            }
        }
    }
    out
}

/// Formatting each tree of the corpus gives the text the formatter gave
/// before it printed canonicalized trees (`data/canonical_format.json`).
#[test]
fn formatting_is_unchanged_by_canonicalizing_first() {
    let expected: Vec<(String, String)> =
        serde_json::from_str(include_str!("data/canonical_format.json")).unwrap();
    let got: Vec<(String, String)> = texts()
        .into_iter()
        .map(|(catalog, text, query)| (text, format_query(&query, &catalog).unwrap()))
        .collect();
    assert_eq!(got.len(), expected.len());
    for (got, expected) in got.iter().zip(&expected) {
        assert_eq!(got, expected);
    }
    // A canonical tree formats as the tree of its recorded text does. That
    // is the recorded text itself except where an AND kept one operand:
    // `(a)` reads as `a`, which formats without the parentheses.
    for ((catalog, text, mut query), (_, recorded)) in texts().into_iter().zip(&expected) {
        let reparsed = parse(recorded, &catalog).unwrap();
        canonicalize(&mut query, &catalog).unwrap();
        assert_eq!(
            format_query(&query, &catalog).unwrap(),
            format_query(&reparsed, &catalog).unwrap(),
            "{text}"
        );
    }
}

/// Canonicalizing a tree gives the tree its recorded canonical text parses
/// to.
#[test]
fn a_canonical_tree_is_its_canonical_text_parsed() {
    let expected: Vec<(String, String)> =
        serde_json::from_str(include_str!("data/canonical_format.json")).unwrap();
    for ((catalog, text, mut query), (_, canonical)) in texts().into_iter().zip(&expected) {
        let reparsed = parse(canonical, &catalog).unwrap();
        canonicalize(&mut query, &catalog).unwrap();
        assert_eq!(tree(&query), tree(&reparsed), "{text}");
    }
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

/// Writes `data/canonical_format.json` from the formatter as it stands.
#[test]
#[ignore]
fn record_the_canonical_formats() {
    let rows: Vec<(String, String)> = texts()
        .into_iter()
        .map(|(catalog, text, query)| (text, format_query(&query, &catalog).unwrap()))
        .collect();
    std::fs::write(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/canonical_format.json"
        ),
        serde_json::to_string_pretty(&rows).unwrap(),
    )
    .unwrap();
}
