//! Binding a parsed tree types it exactly as the parser typed the text: the
//! same scopes, the same operands, the same tree, and the same refusals when
//! a source's output becomes known only at binding.
use super::*;
use crate::catalog::{OutputSchema, OutputSource, SourceOutput};
use proptest::prelude::*;

#[path = "../../tests/support/mod.rs"]
mod support;

const SOURCES: &[&str] = &[
    "",
    "commands",
    "commands where",
    "events where",
    "query:recent",
    "query:recent where",
];
const CONDITIONS: &[&str] = &[
    "",
    "exit_code:0",
    "exit_code:(1|2)",
    "exit_code > 1",
    "duration * 2 > 10",
    "cwd:/tmp",
    "command ~ git",
    "since:7d",
    "until:2026-01-01",
    "exit_code between 1 and 3",
    "when in last week",
    "exit_code in (commands | fields exit_code)",
    "NOT host:a",
    "(exit_code:1 OR exit_code:2)",
    "abs(exit_code) > 1",
    "len(command) > 3",
    "case_eq(command, git)",
    "seq(exit_code:1 -> exit_code:2)",
    "exists events(source:x)",
    "before(commands where exit_code:1) within 5m",
    "near(commands) within 3 steps",
    "near(query:recent) within 5m",
    "\"two words\"",
    "deploy*",
    "state:unknown",
    "source:x",
    "reop:x",
    "exit_code:many",
];
const TRANSFORMS: &[&str] = &[
    "| where exit_code:1",
    "| where match.exit_code:1",
    "| sort by when desc",
    "| sort by random",
    "| sort by exit_code, when",
    "| group by host",
    "| group by day(when) as day",
    "| agg count",
    "| agg sum(duration), max(exit_code)",
    "| agg covered(start, end)",
    "| count",
    "| fields command, exit_code as code",
    "| fields exit_code + 1 as next",
    "| limit 5",
    "| first 2",
    "| distinct",
    "| union (commands where exit_code:1)",
    "| except (commands)",
    "| diff (commands)",
    "| join near (commands) within 5m",
    "| join near (query:recent) within 5m",
    "| fields abs(match.exit_code) as code",
    "| join (events) on id = id",
    "| matches",
    "| fill",
    "| events where source:x",
    "| where code:1",
    "| where count > 2",
    "| sort by count desc",
];

/// The sinex synthetic catalog with one saved query's output declared.
fn with_outputs() -> Catalog {
    let mut catalog = support::sinex();
    let commands = catalog.unit("commands").unwrap().clone();
    catalog.source_outputs.push(SourceOutput {
        source: OutputSource::Saved {
            name: "recent".into(),
            arguments: Vec::new(),
        },
        schema: OutputSchema {
            unit: Some("commands".into()),
            fields: commands
                .fields
                .iter()
                .filter(|field| {
                    ["command", "exit_code", "when", "host", "id", "duration"]
                        .contains(&field.name.as_str())
                })
                .cloned()
                .collect(),
            main_time: Some("when".into()),
            match_units: Some(Vec::new()),
        },
    });
    catalog
}

fn text(source: &str, condition: &str, transforms: &[&str]) -> String {
    let mut parts = vec![source, condition];
    parts.extend(transforms);
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// One query: what binding the parsed tree gives against `bound_catalog`
/// is what parsing the text against `bound_catalog` gives. Returns whether
/// the text was a query.
fn agrees(text: &str, parse_catalog: &Catalog, bound_catalog: &Catalog) -> Result<bool, String> {
    let Ok(tree) = crate::parse::parse(text, parse_catalog) else {
        return Ok(false);
    };
    let bound = bind(&tree, bound_catalog);
    match crate::parse::parse_typed(text, bound_catalog) {
        Ok(typed) => {
            let bound = bound.map_err(|error| format!("{text}: bind refused: {error:?}"))?;
            if bound.typing() != &typed.typing {
                return Err(format!("{text}: typing differs"));
            }
            if bound.query() != &typed.query {
                return Err(format!(
                    "{text}: tree differs\n bound {:?}\n typed {:?}",
                    bound.query(),
                    typed.query
                ));
            }
            Ok(true)
        }
        Err(refusal) => {
            let error = match bound {
                Ok(_) => {
                    return Err(format!(
                        "{text}: bound although the text is refused: {refusal:?}"
                    ));
                }
                Err(error) => error,
            };
            if (error.kind, &error.message) != (refusal.kind, &refusal.message) {
                return Err(format!(
                    "{text}: bind refused {error:?}, parse refused {refusal:?}"
                ));
            }
            Ok(true)
        }
    }
}

/// Every source with every condition and every transform, and every pair of
/// transforms after a plain source: binding agrees with parsing, both when
/// the catalog is the one the text was parsed with and when a saved
/// query's output becomes known only at binding.
#[test]
fn binding_a_parsed_tree_agrees_with_parsing_its_text() {
    let plain = support::sinex();
    let known = with_outputs();
    let mut texts = Vec::new();
    for source in SOURCES {
        for condition in CONDITIONS {
            if source.ends_with("where") && condition.is_empty() {
                continue;
            }
            texts.push(text(source, condition, &[]));
            for transform in TRANSFORMS {
                texts.push(text(source, condition, &[transform]));
            }
        }
    }
    for first in TRANSFORMS {
        for second in TRANSFORMS {
            texts.push(text("commands", "", &[first, second]));
            texts.push(text("query:recent", "", &[first, second]));
        }
    }
    let mut queries = 0;
    let mut failures = Vec::new();
    for text in &texts {
        for (parse_catalog, bound_catalog) in [(&known, &known), (&plain, &known)] {
            match agrees(text, parse_catalog, bound_catalog) {
                Ok(true) => queries += 1,
                Ok(false) => {}
                Err(failure) => failures.push(failure),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The fragments are mostly valid together; a grammar change that made
    // them fail to parse would leave this test checking nothing.
    assert!(
        queries > texts.len() / 2,
        "{queries} queries in two catalog pairings of {} texts",
        texts.len()
    );
}

proptest! {
    #[test]
    fn binding_a_generated_parsed_tree_agrees_with_parsing_its_text(
        source in prop::sample::select(SOURCES),
        condition in prop::sample::select(CONDITIONS),
        transforms in prop::collection::vec(prop::sample::select(TRANSFORMS), 0..5),
        output_known_when_parsed in any::<bool>(),
    ) {
        let known = with_outputs();
        let plain = support::sinex();
        let parse_catalog = if output_known_when_parsed { &known } else { &plain };
        let text = text(source, condition, &transforms);
        prop_assert_eq!(agrees(&text, parse_catalog, &known).err(), None);
    }
}

#[test]
fn polylogue_forms_bind_as_they_parse() {
    let catalog = support::polylogue();
    let mut queries = 0;
    for text in [
        "origin:demo NOT tag:old OR title:demo",
        "messages where written_by:model | group by session | agg count",
        "last with messages(text)[written_by:model, last:1]",
        "sessions | sort by rank",
        "sessions where similar:\"rate limit\"",
        "sessions | group by origin | where count > 1 | sort by count desc",
        "messages | fields text, session as s | where s:x",
        "sessions | diff (sessions where origin:demo)",
    ] {
        match agrees(text, &catalog, &catalog) {
            Ok(true) => queries += 1,
            Ok(false) => {}
            Err(failure) => panic!("{failure}"),
        }
    }
    assert!(queries >= 4, "{queries}");
}

#[test]
fn partial_call_lineage_keeps_known_inputs_for_completion() {
    use crate::scope::NodePath;
    let parsed = crate::parse::parse_typed(
        "query:recent | fields abs(case_eq(x, 1, len(y))) as size",
        &support::sinex(),
    )
    .unwrap();
    let root = NodePath::default()
        .field("transforms")
        .index(0)
        .field("kind")
        .field("columns")
        .index(0)
        .field("expression");
    let call = root.field("arguments").index(0);
    let length = call.field("arguments").index(2);
    assert_eq!(
        parsed
            .typing
            .operands()
            .map(|op| (op.path, op.result.field.name.as_str()))
            .collect::<Vec<_>>(),
        [(root, "abs"), (call, "case_eq"), (length, "len")],
    );
}

#[test]
fn deep_partial_calls_keep_known_paths_through_unknown_inputs() {
    use crate::scope::{NodePath, Origin, PathElement};
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let depth = 1000;
            let catalog = support::sinex();
            let text = format!(
                "query:recent | fields {}case_eq(x,1,len(y)){} as size",
                "abs(".repeat(depth),
                ")".repeat(depth)
            );
            let typed = || crate::parse::parse_typed(&text, &catalog).unwrap().typing;
            let typing = typed();
            assert_eq!(typing, typed());
            let mut path = NodePath::default()
                .field("transforms")
                .index(0)
                .field("kind")
                .field("columns")
                .index(0)
                .field("expression");
            for _ in 0..depth {
                path.0.extend([
                    PathElement::Field("arguments".into()),
                    PathElement::Index(0),
                ]);
            }
            let conditional = typing.operand(&path).unwrap().unwrap();
            assert!(matches!(conditional.result.origin, Origin::Generated));
            assert!(matches!(
                typing.operand(&path.field("arguments").index(0)),
                Ok(None)
            ));
            assert_eq!(
                typing
                    .operand(&path.field("arguments").index(2))
                    .unwrap()
                    .unwrap()
                    .result
                    .field
                    .name,
                "len"
            );
            assert_eq!(typing.operands().count(), depth + 2);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn discovery_and_binding_reach_sources_inside_aggregate_conditions() {
    // An incoming tree can contain a unit the catalog doesn't recognize.
    let catalog = support::polylogue();
    let mut query = crate::parse::parse("sessions | agg share(errors = 0)", &catalog).unwrap();
    let TransformKind::Aggregate { aggregates } = &mut query.transforms[0].kind else {
        panic!()
    };
    let AggregateFunction::Share(condition) = &mut aggregates[0].function else {
        panic!()
    };
    condition.kind = ConditionKind::In {
        left: Expression::field("errors"),
        query: Box::new(Query {
            source: Source::Unit {
                unit: "external.rows".into(),
                implicit: true,
                condition: None,
            },
            attach: vec![],
            transforms: vec![],
        }),
    };
    assert_eq!(query.namespaces(), BTreeSet::from(["external".into()]));
    assert!(
        check_query(&query, &catalog)
            .unwrap_err()
            .message
            .contains("external.rows")
    );
}
