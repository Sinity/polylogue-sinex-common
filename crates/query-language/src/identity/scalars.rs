//! Type-aware scalar spelling, preserving numeric-looking text as text.
use crate::check::{Checker, Scope, typing::Stage};
use crate::{
    ast::*,
    catalog::{Catalog, Field, FieldKind, UnknownRule},
};
type Scopes<'a> = std::slice::Iter<'a, Vec<Stage>>;

pub(super) fn canonicalize(query: &mut Query, catalog: &Catalog) -> Result<(), crate::Error> {
    // Formatting also compares syntax before saved outputs are available.
    // Use binding's scope walk, but preserve the written tree: elaborating a
    // time bound, for example, would hide a wrongly supplied time field.
    let mut checker = Checker::for_tree(catalog);
    let mut syntax = query.clone();
    // A subquery can be identified on its own. Its implicit unit was
    // inherited when parsed and need not be the catalog default.
    if let Source::Unit { implicit, .. } = &mut syntax.source {
        *implicit = false;
    }
    checker.query(&mut syntax, None)?;
    let mut scopes = checker.captures.iter();
    canonicalize_into(query, &checker, &mut scopes);
    debug_assert!(scopes.next().is_none());
    Ok(())
}

fn field(scope: &Scope, expression: &Expression, checker: &Checker) -> Option<Field> {
    crate::depth::deeper(|| match expression {
        Expression::Field { name } => checker.scope_field(scope, name).cloned(),
        Expression::Function { name, arguments } if name == "case_eq" || name == "abs" => arguments
            .get(if name == "abs" { 0 } else { 2 })
            .and_then(|argument| field(scope, argument, checker)),
        Expression::Function { .. } | Expression::Arithmetic { .. } => Some(Field {
            kind: checker.declared_kind(scope, expression)?,
            ..Field::default()
        }),
        _ => None,
    })
}
fn value(value: &mut Value, field: &Field) {
    crate::depth::deeper(|| match value {
        Value::Set { values } => {
            for value in values {
                self::value(value, field);
            }
        }
        Value::Scalar { text, quoted } => {
            if !*quoted
                && matches!(&field.unknown,UnknownRule::Word(word) if word.eq_ignore_ascii_case(text))
            {
                *value = Value::Unknown;
                return;
            }
            if let Some(canonical) = field
                .values
                .iter()
                .find(|candidate| candidate.eq_ignore_ascii_case(text))
            {
                *text = canonical.clone();
            }
            let kind = match &field.kind {
                FieldKind::List(kind) => kind.as_ref(),
                kind => kind,
            };
            let normalized = match kind {
                FieldKind::Integer | FieldKind::Number => crate::number::canonical(text),
                FieldKind::Money => crate::number::canonical(
                    text.strip_suffix("usd")
                        .unwrap_or(text)
                        .strip_prefix('$')
                        .unwrap_or(text.strip_suffix("usd").unwrap_or(text)),
                )
                .map(|s| format!("{s}usd")),
                FieldKind::Duration => {
                    crate::time::duration(text).map(|d| format!("{}ns", d.as_nanos()))
                }
                FieldKind::Bool
                    if text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("false") =>
                {
                    Some(text.to_ascii_lowercase())
                }
                FieldKind::Time => text
                    .parse::<jiff::Timestamp>()
                    .ok()
                    .map(|at| at.to_string()),
                _ => None,
            };
            if let Some(normalized) = normalized {
                *text = normalized;
            }
            // The field, not the quotes, gives this value its kind.
            *quoted = false;
        }
        _ => {}
    })
}
fn unquote(v: &mut Value) {
    crate::depth::deeper(|| match v {
        Value::Set { values } => values.iter_mut().for_each(unquote),
        Value::Scalar { quoted, .. } => *quoted = false,
        _ => {}
    })
}
fn duration_value(v: &mut Value) {
    value(
        v,
        &Field {
            kind: FieldKind::Duration,
            ..Field::default()
        },
    );
}
fn distance(d: &mut Distance) {
    if let Distance::Time { duration } = d {
        duration_value(duration);
    }
}
/// Literals inside expressions take the spelling of their own literal kind.
fn expression(e: &mut Expression, scope: &Scope, checker: &Checker) {
    crate::depth::deeper(|| match e {
        Expression::Value {
            value:
                Value::Scalar {
                    text,
                    quoted: false,
                },
        } if crate::parse::is_duration(text) => {
            if let Some(d) = crate::time::duration(text) {
                *text = format!("{}ns", d.as_nanos());
            }
        }
        Expression::Value {
            value:
                Value::Scalar {
                    text,
                    quoted: false,
                },
        } => {
            if let Some(canonical) = crate::number::canonical(text) {
                *text = canonical;
            }
        }
        Expression::Function { name, arguments } if name == "case_eq" && arguments.len() == 3 => {
            let left = field(scope, &arguments[0], checker);
            let right = field(scope, &arguments[1], checker);
            for (index, argument) in arguments.iter_mut().enumerate() {
                let contextual = match index {
                    0 => right.as_ref(),
                    1 => left.as_ref(),
                    _ => None,
                };
                if let (Some(declared), Expression::Value { value: v }) =
                    (contextual, &mut *argument)
                {
                    value(v, declared);
                } else {
                    expression(argument, scope, checker);
                }
            }
        }
        Expression::Function { arguments, .. } => {
            for argument in arguments {
                expression(argument, scope, checker);
            }
        }
        Expression::Arithmetic { left, right, .. } => {
            expression(left, scope, checker);
            expression(right, scope, checker);
        }
        _ => {}
    })
}
fn condition(c: &mut Condition, scope: &Scope, checker: &Checker, scopes: &mut Scopes<'_>) {
    crate::depth::deeper(|| match &mut c.kind {
        ConditionKind::And { conditions } | ConditionKind::Or { conditions } => {
            for c in conditions {
                condition(c, scope, checker, scopes);
            }
        }
        ConditionKind::Not { condition: c } => condition(c, scope, checker, scopes),
        ConditionKind::Match {
            field: name,
            value: v,
        } => {
            if let Some(f) = checker.scope_field(scope, name) {
                value(v, f);
            }
        }
        ConditionKind::Compare { left, right, .. } => {
            let declared = field(scope, left, checker);
            expression(left, scope, checker);
            match right {
                // The compared side, not the quotes, types this value.
                Expression::Value { value: v } => match declared {
                    Some(f) => value(v, &f),
                    None => unquote(v),
                },
                other => expression(other, scope, checker),
            }
        }
        ConditionKind::Since {
            field: name,
            value: v,
        }
        | ConditionKind::Until {
            field: name,
            value: v,
        } => {
            if let Some(f) = checker.scope_field(scope, name) {
                value(v, f);
            }
        }
        ConditionKind::Between { left, from, to } => {
            if let Some(f) = field(scope, left, checker) {
                value(from, &f);
                value(to, &f);
            }
            expression(left, scope, checker);
        }
        ConditionKind::TimeRange { left, .. } => expression(left, scope, checker),
        ConditionKind::Exists { unit, condition: c }
        | ConditionKind::Count {
            unit, condition: c, ..
        } => {
            if let Some(c) = c {
                condition(c, &Scope::new(unit.clone()), checker, scopes);
            }
        }
        ConditionKind::In { left, query } => {
            expression(left, scope, checker);
            canonicalize_into(query, checker, scopes);
        }
        ConditionKind::Order {
            query,
            within,
            pick,
            ..
        } => {
            let inner = canonicalize_into(query, checker, scopes);
            if let MatchChoice::FirstBy { keys } = pick {
                let candidate = checker.match_scope(&inner, within.as_ref());
                for key in keys {
                    expression(&mut key.expression, &candidate, checker);
                }
            }
            if let Some(within) = within {
                distance(within);
            }
        }
        ConditionKind::Sequence {
            unit, steps, gaps, ..
        } => {
            for c in steps {
                condition(c, &Scope::new(unit.clone()), checker, scopes);
            }
            for gap in gaps {
                if let Gap::Within { distance: d } = gap {
                    distance(d);
                }
            }
        }
        ConditionKind::Extension { arguments, .. } => arguments
            .iter_mut()
            .for_each(|a| argument(a, scope, checker, scopes)),
        _ => {}
    })
}
fn argument(a: &mut ExtensionArgument, scope: &Scope, checker: &Checker, scopes: &mut Scopes<'_>) {
    match a {
        ExtensionArgument::Condition(c) => condition(c, scope, checker, scopes),
        ExtensionArgument::Query(q) => {
            canonicalize_into(q, checker, scopes);
        }
        ExtensionArgument::Expression(e) => expression(e, scope, checker),
        ExtensionArgument::Optional(arguments) | ExtensionArgument::List(arguments) => arguments
            .iter_mut()
            .for_each(|a| argument(a, scope, checker, scopes)),
        _ => {}
    }
}
// Binding records queries in syntax preorder, including nested operands.
fn canonicalize_into(query: &mut Query, checker: &Checker, scopes: &mut Scopes<'_>) -> Scope {
    crate::depth::deeper(|| {
        let typed = scopes.next().expect("each bound query has a scope");
        let scope = &typed[0].scope;
        match &mut query.source {
            Source::Unit {
                unit,
                implicit,
                condition: c,
            } => {
                if let Some(u) = checker.catalog.unit(unit) {
                    *unit = u.name.clone();
                    *implicit = false;
                }
                if let Some(c) = c {
                    condition(c, scope, checker, scopes);
                }
            }
            Source::Saved {
                condition: Some(c), ..
            }
            | Source::Result {
                condition: Some(c), ..
            } => condition(c, scope, checker, scopes),
            _ => {}
        }
        for attachment in &mut query.attach {
            for window in &mut attachment.windows {
                if let Window::Where(c) = window {
                    condition(c, &Scope::new(attachment.unit.clone()), checker, scopes);
                }
            }
        }
        for (index, transform) in query.transforms.iter_mut().enumerate() {
            let scope = &typed[index].scope;
            match &mut transform.kind {
                TransformKind::Where { condition: c } => condition(c, scope, checker, scopes),
                TransformKind::Scope {
                    condition: Some(c), ..
                } => condition(c, &typed[index + 1].scope, checker, scopes),
                TransformKind::Sort { keys } => {
                    for key in keys {
                        expression(&mut key.expression, scope, checker);
                    }
                }
                TransformKind::Group { keys } | TransformKind::Fields { columns: keys } => {
                    for key in keys {
                        expression(&mut key.expression, scope, checker);
                    }
                }
                TransformKind::Aggregate { aggregates } => {
                    let input = scope.group_input.as_deref().unwrap_or(scope);
                    for aggregate in aggregates {
                        for argument in &mut aggregate.arguments {
                            expression(argument, input, checker);
                        }
                        if let AggregateFunction::Share(c) = &mut aggregate.function {
                            condition(c, input, checker, scopes);
                        }
                    }
                }
                TransformKind::Combine { query, .. } | TransformKind::Diff { query } => {
                    canonicalize_into(query, checker, scopes);
                }
                TransformKind::Join { query, on } => {
                    canonicalize_into(query, checker, scopes);
                    if let JoinOn::Order {
                        within: Some(within),
                        ..
                    } = on
                    {
                        distance(within);
                    }
                }
                TransformKind::Extension { arguments, .. } => arguments
                    .iter_mut()
                    .for_each(|a| argument(a, scope, checker, scopes)),
                _ => {}
            }
        }
        typed[query.transforms.len()].scope.clone()
    })
}
