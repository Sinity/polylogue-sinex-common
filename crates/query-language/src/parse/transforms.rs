//! The stages after `|`: transforms, joins and aggregates.
use super::*;

impl Parser<'_> {
    pub(super) fn transform(&mut self, scope: &mut Scope) -> Result<Transform, Error> {
        let start = self.pos();
        let t = self.name()?;
        let word = t.text.to_ascii_lowercase();
        let kind = match word.as_str() {
            "where" => {
                let condition = self.condition(scope)?;
                self.check.where_scope(scope, &condition);
                TransformKind::Where { condition }
            }
            "since" | "until" => {
                let error = Error::new(
                    ErrorKind::InvalidQuery,
                    "time bounds are conditions; write them after where",
                    start,
                );
                // Suggest the joined bound only for a value that reads as a time.
                return Err(
                    match self.peek().filter(|next| {
                        (next.quoted || !is_symbol(&next.text))
                            && (next.text.starts_with('$')
                                || crate::time::is_time_expression(&next.text))
                    }) {
                        Some(next) => {
                            let bound = Span {
                                start: t.span.start,
                                end: next.span.end,
                            };
                            let value = &self.text[next.span.start..next.span.end];
                            error.suggestion(self.replace(bound, &format!("where {word}:{value}")))
                        }
                        None => error,
                    },
                );
            }
            "sort" => {
                if !self.take("by") {
                    return Err(Error::new(
                        ErrorKind::InvalidQuery,
                        "sort is written `sort by KEY`",
                        start,
                    )
                    .suggestion(self.replace(t.span, &format!("{} by", t.text))));
                }
                let mut keys = Vec::new();
                loop {
                    let expression =
                        if self.is("random") && !self.check.may_have_field(scope, "random") {
                            self.at += 1;
                            let mut arguments = Vec::new();
                            if self.take("(") && !self.take(")") {
                                let n = self.number()?;
                                arguments.push(Expression::value(Value::scalar(n.to_string())));
                                self.expect(")")?;
                            }
                            Expression::Function {
                                name: "random".into(),
                                arguments,
                            }
                        } else if self.is("rank") && !self.check.may_have_field(scope, "rank") {
                            self.at += 1;
                            Expression::field("rank")
                        } else {
                            self.expression(scope, Place::Condition)?
                        };
                    let descending = self.take("desc");
                    if !descending {
                        self.take("asc");
                    }
                    keys.push(SortKey {
                        expression,
                        descending,
                    });
                    if !self.take(",") {
                        break;
                    }
                }
                TransformKind::Sort { keys }
            }
            "group" => {
                self.expect("by")?;
                let mut keys = Vec::new();
                loop {
                    let expression = self.expression(scope, Place::Condition)?;
                    let name = if self.take("as") {
                        Some(self.name()?.text)
                    } else {
                        None
                    };
                    keys.push(Column { expression, name });
                    if !self.take(",") {
                        break;
                    }
                }
                self.check.group_scope(scope, &keys);
                TransformKind::Group { keys }
            }
            "agg" => TransformKind::Aggregate {
                aggregates: self.aggregates(scope, false)?,
            },
            // `| count` is exactly `| agg count`.
            "count" => {
                self.at -= 1;
                TransformKind::Aggregate {
                    aggregates: self.aggregates(scope, true)?,
                }
            }
            "limit" => TransformKind::Limit {
                count: self.number()?,
            },
            "offset" => {
                if self.query_end() && self.check.may_have_field(scope, &t.text) {
                    return Err(Error::new(
                        ErrorKind::InvalidQuery,
                        "`offset` is a field and a transform; supply a count or quote it to search",
                        t.span.start,
                    )
                    .suggestion(self.replace(t.span, "\"offset\"")));
                }
                TransformKind::Offset {
                    count: self.number()?,
                }
            }
            "first" => {
                let count = self.number()?;
                self.check.first_scope(scope);
                TransformKind::First { count }
            }
            "distinct" => TransformKind::Distinct,
            "matches" => {
                self.check.matches_scope(scope, start)?;
                TransformKind::Matches
            }
            "fill" => {
                self.check.fill_scope(scope, self.pos())?;
                TransformKind::Fill
            }
            "fields" => {
                let mut columns = Vec::new();
                loop {
                    let expression = self.expression(scope, Place::Column)?;
                    let name = if self.take("as") {
                        Some(self.name()?.text)
                    } else {
                        None
                    };
                    columns.push(Column { expression, name });
                    if !self.take(",") {
                        break;
                    }
                }
                self.check.fields_scope(scope, &columns, start)?;
                TransformKind::Fields { columns }
            }
            "union" | "intersect" | "except" | "fuse" => {
                let (query, inner) = self.query_in(scope)?;
                let how = match word.as_str() {
                    "union" => Combination::Union,
                    "intersect" => Combination::Intersect,
                    "except" => Combination::Except,
                    _ => Combination::Fuse,
                };
                self.check.check_combination(scope, &inner, how, start)?;
                TransformKind::Combine {
                    how,
                    query: Box::new(query),
                }
            }
            "join" => self.join(scope, start)?,
            "diff" => {
                let (query, inner) = self.query_in(scope)?;
                self.check.diff_scope(scope, &inner, start)?;
                TransformKind::Diff {
                    query: Box::new(query),
                }
            }
            "as" => {
                self.expect("of")?;
                let sequence = self.take("seq");
                TransformKind::AsOf {
                    value: self.value()?,
                    sequence,
                }
            }
            _ => {
                if let Some(extension) = self
                    .catalog
                    .extensions
                    .iter()
                    .find(|e| {
                        e.position == ExtensionPosition::Transform
                            && e.name.eq_ignore_ascii_case(&t.text)
                    })
                    .cloned()
                {
                    let arguments = self.extension_arguments(scope, &extension.arguments)?;
                    TransformKind::Extension {
                        name: extension.name,
                        arguments,
                    }
                } else if let Some(unit) = self.catalog.unit(&t.text) {
                    *scope = Scope::new(unit.name.clone());
                    let condition = if self.take("where") {
                        Some(self.condition(scope)?)
                    } else {
                        None
                    };
                    self.check.unit_condition_scope(scope, condition.as_ref());
                    TransformKind::Scope {
                        unit: scope.unit.clone(),
                        condition,
                    }
                } else if AggregateFunction::is_name(t.text.split(':').next().unwrap_or("")) {
                    return Err(Error::new(
                        ErrorKind::InvalidQuery,
                        "aggregates follow agg",
                        start,
                    )
                    .suggestion(self.replace(t.span, &format!("agg {}", t.text))));
                } else {
                    let names: Vec<&str> = crate::catalog::TRANSFORMS
                        .iter()
                        .map(|transform| transform.name)
                        .chain(self.catalog.units.iter().map(|u| u.name.as_str()))
                        .chain(
                            self.catalog
                                .extensions
                                .iter()
                                .filter(|e| e.position == ExtensionPosition::Transform)
                                .map(|e| e.name.as_str()),
                        )
                        .collect();
                    return Err(self.check.near_miss(
                        &t.text,
                        t.span,
                        format!("`{}` is not a transform or a unit", t.text),
                        ErrorKind::InvalidQuery,
                        names,
                    ));
                }
            }
        };
        self.check.finish_transform(scope, &kind);
        Ok(Transform {
            span: Span {
                start,
                end: self.end(),
            },
            kind,
        })
    }
    fn join(&mut self, scope: &mut Scope, start: usize) -> Result<TransformKind, Error> {
        if self.is("(") {
            let (query, inner) = self.query_in(scope)?;
            self.expect("on")?;
            let left = self.name()?;
            self.check.check_field(scope, &left.text, left.span.start)?;
            self.expect("=")?;
            let right = self.name()?;
            self.check
                .check_field(&inner, &right.text, right.span.start)?;
            self.check.expose_inner(scope, &inner, None);
            return Ok(TransformKind::Join {
                query: Box::new(query),
                on: JoinOn::Key {
                    left: left.text,
                    right: right.text,
                },
            });
        }
        let word = self.name()?;
        let Some(relation) = OrderRelation::parse(&word.text) else {
            return Err(Error::new(
                ErrorKind::InvalidQuery,
                "join takes an order relation (near, before, after, during, containing) or `(QUERY) on F = G`",
                word.span.start,
            ));
        };
        let (query, inner) = self.query_in(scope)?;
        let (within, at, order_scope) = self.order_options(relation, scope, &inner, start)?;
        self.check.expose_inner(scope, &inner, within.as_ref());
        Ok(TransformKind::Join {
            query: Box::new(query),
            on: JoinOn::Order {
                relation,
                within,
                at,
                scope: order_scope,
            },
        })
    }
    /// `agg A, …`; `single` reads the one aggregate of `| count`.
    fn aggregates(&mut self, scope: &mut Scope, single: bool) -> Result<Vec<Aggregate>, Error> {
        let mut aggregates = Vec::new();
        let rows = self.check.begin_aggregates(scope);
        loop {
            let t = self.name()?;
            if let Some((name, field)) = t.text.split_once(':')
                && AggregateFunction::is_name(name)
            {
                let mut error = Error::new(
                    ErrorKind::InvalidQuery,
                    "aggregates are written as functions: sum(cost)",
                    t.span.start,
                );
                if !field.is_empty() {
                    error = error.suggestion(self.replace(t.span, &format!("{name}({field})")));
                }
                return Err(error);
            }
            let mut arguments = Vec::new();
            let function = if t.text.eq_ignore_ascii_case("share") {
                if !self.take("(") {
                    return Err(self.error("share takes a condition in parentheses"));
                }
                let condition = self.condition(&rows)?;
                self.expect(")")?;
                AggregateFunction::Share(Box::new(condition))
            } else {
                AggregateFunction::parse(&t.text).ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidQuery,
                        format!("`{}` is not an aggregate", t.text),
                        t.span.start,
                    )
                    .candidates(
                        crate::catalog::AGGREGATES
                            .iter()
                            .map(|a| a.to_string())
                            .collect(),
                    )
                })?
            };
            if !matches!(function, AggregateFunction::Share(_)) && self.take("(") {
                if !self.is(")") {
                    loop {
                        arguments.push(self.expression(&rows, Place::Column)?);
                        if !self.take(",") {
                            break;
                        }
                    }
                }
                self.expect(")")?;
            }
            self.check
                .check_aggregate_arguments(&rows, &function, &arguments, t.span.start)?;
            let name = if self.take("as") {
                Some(self.name()?.text)
            } else {
                None
            };
            let aggregate = Aggregate {
                function,
                arguments,
                name,
            };
            self.check
                .add_aggregate(scope, &rows, &aggregate, &aggregates, t.span.start)?;
            aggregates.push(aggregate);
            if single || !self.take(",") {
                break;
            }
        }
        Ok(aggregates)
    }
}
