//! Capture the checker's scopes. Walking the returned tree assigns addresses;
//! it never reconstructs group, projection, or aggregate transitions.
use super::*;
use crate::parse::is_money;
use crate::scope::{
    FieldInfo, FieldResult, Input, NodePath, OperandNode, OperandRoot, Origin, QueryScope,
    TransformScope, TypeRule, Typing,
};

/// One incoming scope and the projections checked against it. The final
/// stage contains just the query's output scope.
pub(crate) struct Stage {
    pub(crate) scope: Scope,
    expressions: Vec<Vec<OperandNode>>,
}
impl Checker<'_> {
    pub(crate) fn begin_query(&mut self) {
        self.query_stack.push(self.captures.len());
        if self.capture_types {
            self.captures.push(Vec::new());
        }
    }
    pub(crate) fn capture_scope(&mut self, scope: &Scope) {
        if self.capture_types {
            let query = *self.query_stack.last().unwrap();
            self.captures[query].push(Stage {
                scope: scope.clone(),
                expressions: Vec::new(),
            });
        }
    }
    pub(crate) fn transform_path(&self) -> NodePath {
        if !self.capture_types {
            return NodePath::default();
        }
        let query = *self.query_stack.last().expect("transform belongs to query");
        NodePath::default()
            .field("$query")
            .index(query)
            .field("transforms")
            .index(self.captures[query].len() - 1)
            .field("kind")
    }
    fn field_info(&self, scope: &Scope, name: &str) -> Option<FieldInfo> {
        Self::info(scope, self.lookup(scope, name))
    }
    fn info(scope: &Scope, lookup: Lookup<'_>) -> Option<FieldInfo> {
        match lookup {
            Lookup::Native(field) => Some(FieldInfo::new(
                field.clone(),
                Origin::Catalog {
                    unit: scope.unit.clone(),
                    field: field.name.clone(),
                },
            )),
            Lookup::Column(info) => Some(info.clone()),
            Lookup::Deferred | Lookup::Missing => None,
        }
    }
    /// An undeclared type can participate in the same dimension checks as
    /// JSON, but must never be compared as an actual JSON output column.
    pub(crate) fn expression_kind(&self, scope: &Scope, expression: &Expression) -> FieldKind {
        self.declared_kind(scope, expression)
            .unwrap_or(FieldKind::Json)
    }
    // Dimension checks need neither column names nor physical origins. Keep
    // an unresolved operand distinct from a known JSON projection.
    pub(crate) fn declared_kind(
        &self,
        scope: &Scope,
        expression: &Expression,
    ) -> Option<FieldKind> {
        crate::depth::deeper(|| match expression {
            Expression::Field { name } => self.scope_field(scope, name).map(|f| f.kind.clone()),
            Expression::Value { value } => Some(literal_kind(value)),
            Expression::Function { name, arguments } => match function_rule(name) {
                TypeRule::Input(index) => self.declared_kind(scope, arguments.get(index)?),
                TypeRule::Fixed => Some(self.function_kind(name)),
            },
            Expression::Arithmetic {
                operator,
                left,
                right,
            } => arithmetic_result(
                *operator,
                (left, &self.declared_kind(scope, left)?),
                (right, &self.declared_kind(scope, right)?),
            )
            .ok(),
        })
    }
    fn function_kind(&self, name: &str) -> FieldKind {
        if name == "random" {
            FieldKind::Number
        } else {
            self.catalog
                .function(name)
                .ok()
                .flatten()
                .map_or(FieldKind::Json, |function| function.result)
        }
    }
    pub(super) fn expression_info(
        &mut self,
        scope: &Scope,
        expression: &Expression,
    ) -> Option<FieldInfo> {
        let mut nodes = Vec::new();
        let info = self.expression_node(scope, expression, Input::Root, &mut nodes);
        if self.capture_types {
            let query = *self.query_stack.last().unwrap();
            self.captures[query]
                .last_mut()
                .unwrap()
                .expressions
                .push(nodes);
        }
        info
    }
    fn expression_node(
        &self,
        scope: &Scope,
        expression: &Expression,
        step: Input,
        nodes: &mut Vec<OperandNode>,
    ) -> Option<FieldInfo> {
        crate::depth::deeper(|| {
            if let Expression::Value { value } = expression {
                return Some(FieldInfo::new(
                    Field {
                        name: expression.column(),
                        kind: literal_kind(value),
                        ..Field::default()
                    },
                    Origin::Generated,
                ));
            }
            // Reserve the address before descending, then attach the result.
            // Unresolved nodes still lead to any known arguments below them.
            let i = nodes.len();
            if self.capture_types {
                nodes.push(OperandNode {
                    step,
                    end: 0,
                    result: None,
                });
            }
            let result = self.expression_result(scope, expression, step, nodes);
            if self.capture_types {
                nodes[i].end = nodes.len();
                nodes[i].result = result.clone();
            }
            result
        })
    }
    fn expression_result(
        &self,
        scope: &Scope,
        expression: &Expression,
        step: Input,
        nodes: &mut Vec<OperandNode>,
    ) -> Option<FieldInfo> {
        let mut child = |input, expr: &Expression| self.expression_node(scope, expr, input, nodes);
        match expression {
            Expression::Value { .. } => unreachable!(),
            Expression::Field { name } => self.field_info(scope, name),
            Expression::Function { name, arguments } => {
                let arguments: Vec<_> = if name == "random" {
                    Vec::new()
                } else {
                    arguments
                        .iter()
                        .enumerate()
                        .map(|(i, a)| child(Input::Argument(i), a))
                        .collect()
                };
                let rule = function_rule(name);
                let mut field = match rule {
                    TypeRule::Input(index) => arguments.get(index)?.as_ref()?.field.clone(),
                    TypeRule::Fixed => Field {
                        kind: self.function_kind(name),
                        ..Default::default()
                    },
                };
                field.name.clone_from(name);
                let origin = match arguments.into_iter().collect::<Option<_>>() {
                    Some(arguments) => Origin::Function {
                        name: name.clone(),
                        arguments,
                        rule,
                    },
                    None => Origin::Generated,
                };
                Some(FieldInfo::new(field, origin))
            }
            Expression::Arithmetic {
                operator,
                left,
                right,
            } => {
                if !self.capture_types {
                    return Some(FieldInfo::new(
                        Field {
                            kind: self.declared_kind(scope, expression)?,
                            ..Field::default()
                        },
                        Origin::Generated,
                    ));
                }
                let l = child(Input::Left, left);
                let r = child(Input::Right, right);
                let (l, r) = l.zip(r)?;
                let kind =
                    arithmetic_result(*operator, (left, &l.field.kind), (right, &r.field.kind))
                        .ok()?;
                // A chain has one column name. Retaining each arithmetic
                // prefix would keep quadratic bytes in the snapshot.
                let name = match step {
                    Input::Root | Input::Argument(_) => expression.column(),
                    Input::Left | Input::Right => String::new(),
                };
                Some(FieldInfo::new(
                    Field {
                        name,
                        kind,
                        ..Field::default()
                    },
                    Origin::Function {
                        name: operator.symbol().into(),
                        arguments: vec![l, r],
                        rule: TypeRule::Fixed,
                    },
                ))
            }
        }
    }
    pub(crate) fn aggregate_info(
        &self,
        aggregate: &Aggregate,
        inputs: Vec<Option<FieldInfo>>,
        at: NodePath,
    ) -> Option<FieldInfo> {
        let first = inputs.first().and_then(Option::as_ref);
        if first.is_none()
            && matches!(
                aggregate.function,
                AggregateFunction::Avg | AggregateFunction::Covered
            )
        {
            return None;
        }
        let (kind, rule) =
            crate::scope::aggregate_kind(&aggregate.function, first.map(|input| &input.field.kind));
        let mut field = match rule {
            TypeRule::Input(index) => inputs.get(index)?.as_ref()?.field.clone(),
            TypeRule::Fixed => Field::default(),
        };
        field.name = aggregate.column();
        field.kind = kind;
        // Sum does not retain an input's finite vocabulary.
        if matches!(
            aggregate.function,
            AggregateFunction::Sum | AggregateFunction::Avg
        ) {
            field.values.clear();
        }
        let origin = match inputs.into_iter().collect::<Option<_>>() {
            Some(inputs) => Origin::Aggregate {
                at,
                function: aggregate.function.clone(),
                inputs,
                rule,
            },
            None => Origin::Generated,
        };
        Some(FieldInfo::new(field, origin))
    }
    // Carry the borrowed fields through sorting. Looking each name up again
    // would scan the entire unit once per visible column.
    pub(super) fn visible_fields<'s>(&'s self, scope: &'s Scope) -> Vec<(&'s str, Lookup<'s>)> {
        let mut fields: Vec<_> = scope
            .columns
            .fields
            .iter()
            .map(|(name, info)| {
                (
                    name.as_str(),
                    info.as_ref().map_or(Lookup::Deferred, Lookup::Column),
                )
            })
            .collect();
        if scope.columns.include_unit
            && let Some(unit) = self.catalog.unit(&scope.unit)
        {
            fields.extend(
                unit.fields
                    .iter()
                    .map(|field| (field.name.as_str(), Lookup::Native(field))),
            );
            // Stable order gives even deferred explicit columns precedence,
            // then the first declaration, just like lookup.
            fields.sort_by_key(|(name, _)| *name);
            fields.dedup_by_key(|(name, _)| *name);
        }
        fields
    }
    /// A name may be known before its type, e.g. `query:q | fields x as y`.
    pub(super) fn visible<'s>(
        &'s self,
        scope: &'s Scope,
    ) -> impl Iterator<Item = (&'s str, Option<FieldInfo>)> {
        self.visible_fields(scope)
            .into_iter()
            .map(|(name, lookup)| (name, Self::info(scope, lookup)))
    }
    fn snapshot(&self, scope: &Scope, paths: &mut Paths) -> crate::scope::Scope {
        crate::scope::Scope {
            unit: self
                .catalog
                .unit(&scope.unit)
                .filter(|_| scope.keeps_domain)
                .map(|unit| unit.name.clone()),
            fields: self
                .visible(scope)
                .map(|(name, info)| {
                    let mut info = info.unwrap_or_else(|| {
                        FieldInfo::new(
                            // Completion can still offer an explicit alias before binding.
                            Field {
                                name: name.into(),
                                kind: FieldKind::Json,
                                ..Default::default()
                            },
                            Origin::Generated,
                        )
                    });
                    paths.resolve(&mut info);
                    info
                })
                .collect(),
            match_units: scope.patterns.clone(),
        }
    }
}
pub(super) fn function_rule(name: &str) -> TypeRule {
    match name {
        "case_eq" => TypeRule::Input(2),
        "abs" => TypeRule::Input(0),
        _ => TypeRule::Fixed,
    }
}

pub(crate) fn check_arithmetic(
    operator: Arithmetic,
    left: (&Expression, &FieldKind),
    right: (&Expression, &FieldKind),
    at: usize,
) -> Result<FieldKind, Error> {
    arithmetic_result(operator, left, right).map_err(|(l, r)| {
        Error::new(
            ErrorKind::InvalidQuery,
            format!(
                "`{}` cannot combine {} and {}",
                operator.symbol(),
                kind_name(&l),
                kind_name(&r)
            ),
            at,
        )
        .length(1)
    })
}

fn arithmetic_result(
    operator: Arithmetic,
    (left, l): (&Expression, &FieldKind),
    (right, r): (&Expression, &FieldKind),
) -> Result<FieldKind, (FieldKind, FieldKind)> {
    let (l, r) = (
        operand_kind_in(operator, left, l, r),
        operand_kind_in(operator, right, r, l),
    );
    crate::scope::arithmetic_kind(operator, &l, &r).ok_or((l, r))
}

/// The kind of one operand of a comparison or an addition, read against the
/// other operand: a bare number beside money is money (`cost - 2.90`), so
/// money needs no unit suffix in an expression.
pub(crate) fn operand_kind(expression: &Expression, other: &FieldKind) -> FieldKind {
    // The formatter quotes every scalar it renders, so a comparison's literal
    // is typed by its text whether or not it was quoted.
    let kind = match expression {
        Expression::Value {
            value: Value::Scalar { text, .. },
        } => literal_kind(&Value::Scalar {
            text: text.clone(),
            quoted: false,
        }),
        Expression::Value { value } => literal_kind(value),
        _ => return FieldKind::Json,
    };
    if *other == FieldKind::Money && matches!(kind, FieldKind::Integer | FieldKind::Number) {
        FieldKind::Money
    } else {
        kind
    }
}
/// `operand_kind` inside arithmetic: only `+` and `-` read a bare number as
/// money; `cost * 2` and `cost / 2` scale money by a plain number.
pub(crate) fn operand_kind_in(
    operator: Arithmetic,
    expression: &Expression,
    kind: &FieldKind,
    other: &FieldKind,
) -> FieldKind {
    if matches!(expression, Expression::Value { .. })
        && matches!(operator, Arithmetic::Add | Arithmetic::Subtract)
    {
        operand_kind(expression, other)
    } else {
        kind.clone()
    }
}
/// Whether values of the two kinds can be compared. Kinds without a
/// dimension (text, documents, references, booleans) compare with any
/// literal, which the catalog's own value checks govern; numbers, money,
/// durations and times compare only within their dimension. A time compares
/// with text, the spelling of dates and relative times.
pub(crate) fn comparable(left: &FieldKind, right: &FieldKind) -> bool {
    use FieldKind::*;
    let dimension = |kind: &FieldKind| match kind {
        Integer | Number => Some(0),
        Money => Some(1),
        Duration => Some(2),
        Time => Some(3),
        _ => None,
    };
    match (dimension(left), dimension(right)) {
        (Some(3), None) | (None, Some(3)) => true,
        (Some(l), Some(r)) => l == r,
        (Some(_), None) | (None, Some(_)) => matches!(left, Json) || matches!(right, Json),
        (None, None) => true,
    }
}
/// The kind of an unquoted or quoted literal in an expression.
pub(crate) fn literal_kind(value: &Value) -> FieldKind {
    match value {
        Value::Scalar {
            text,
            quoted: false,
        } => {
            if crate::number::is_integer(text) {
                FieldKind::Integer
            } else if crate::number::is_decimal(text) {
                FieldKind::Number
            } else if is_duration(text) {
                FieldKind::Duration
            } else if is_money(text) {
                FieldKind::Money
            } else {
                FieldKind::Text
            }
        }
        _ => FieldKind::Text,
    }
}

pub(crate) fn project(parser: &Checker<'_>, query: &Query) -> Typing {
    crate::depth::deeper(|| {
        let mut walker = Walker {
            parser,
            paths: Vec::with_capacity(parser.captures.len()),
            roots: Vec::new(),
            path: NodePath::default(),
        };
        walker.query(query);
        let Walker {
            paths, mut roots, ..
        } = walker;
        debug_assert_eq!(paths.len(), parser.captures.len());

        // All query addresses are now known. Resolve origins while constructing
        // each snapshot, before sharing its fields between adjacent transforms.
        let mut resolved = Paths {
            queries: &paths,
            fields: Default::default(),
        };
        let queries = parser
            .captures
            .iter()
            .zip(&paths)
            .map(|(capture, path)| {
                let source = parser.snapshot(&capture[0].scope, &mut resolved);
                let mut previous = source.clone();
                let transforms = capture
                    .windows(2)
                    .map(|pair| {
                        let (before, after) = (&pair[0].scope, &pair[1].scope);
                        let next = if Arc::ptr_eq(&before.columns, &after.columns)
                            && before.keeps_domain == after.keeps_domain
                            && before.unit == after.unit
                            && before.patterns == after.patterns
                        {
                            previous.clone()
                        } else {
                            parser.snapshot(after, &mut resolved)
                        };
                        TransformScope {
                            before: std::mem::replace(&mut previous, next.clone()),
                            after: next,
                        }
                    })
                    .collect();
                QueryScope {
                    path: path.clone(),
                    source,
                    transforms,
                }
            })
            .collect();
        for root in &mut roots {
            for node in &mut root.nodes {
                if let Some(info) = &mut node.result {
                    resolved.resolve(info);
                }
            }
        }
        Typing::new(queries, roots)
    })
}
struct Walker<'a, 'b> {
    parser: &'a Checker<'b>,
    paths: Vec<NodePath>,
    roots: Vec<OperandRoot>,
    /// The address of the node being walked. Each level pushes its steps and
    /// pops them on return, so a deep tree holds one path, not one per level.
    path: NodePath,
}
/// One step of a path into the syntax tree.
enum Step {
    Field(&'static str),
    Index(usize),
}
use Step::{Field as F, Index as I};
impl Walker<'_, '_> {
    /// Runs `walk` with `steps` appended to the current path.
    fn at<R>(&mut self, steps: &[Step], walk: impl FnOnce(&mut Self) -> R) -> R {
        let depth = self.path.0.len();
        for step in steps {
            self.path.0.push(match step {
                Step::Field(name) => crate::scope::PathElement::Field((*name).into()),
                Step::Index(index) => crate::scope::PathElement::Index(*index),
            });
        }
        let result = walk(self);
        self.path.0.truncate(depth);
        result
    }
    /// A written field is an operand even while its type is unknown, so a
    /// lookup can tell it from a path that names nothing.
    fn field(&mut self, name: &str, scope: &Scope) {
        let result = self.parser.field_info(scope, name);
        self.root(
            scope,
            vec![OperandNode {
                step: Input::Root,
                end: 1,
                result,
            }],
        );
    }
    fn root(&mut self, scope: &Scope, nodes: Vec<OperandNode>) {
        let unit = self
            .parser
            .catalog
            .unit(&scope.unit)
            .map(|unit| unit.name.clone());
        self.roots.push(OperandRoot {
            path: self.path.clone(),
            unit,
            nodes,
        });
    }
    fn operand(&mut self, scope: &Scope, result: FieldInfo) {
        self.root(
            scope,
            vec![OperandNode {
                step: Input::Root,
                end: 1,
                result: Some(result),
            }],
        );
    }
    fn expression(&mut self, expression: &Expression, scope: &Scope) {
        let mut nodes = Vec::new();
        self.parser
            .expression_node(scope, expression, Input::Root, &mut nodes);
        if !nodes.is_empty() {
            self.root(scope, nodes);
        }
    }
    fn query(&mut self, query: &Query) {
        crate::depth::deeper(|| {
            let id = self.paths.len();
            self.paths.push(self.path.clone());
            let parser = self.parser;
            let capture = &parser.captures[id];
            match &query.source {
                Source::Unit {
                    condition: Some(condition),
                    ..
                }
                | Source::Saved {
                    condition: Some(condition),
                    ..
                }
                | Source::Result {
                    condition: Some(condition),
                    ..
                } => self.at(&[F("source"), F("condition")], |w| {
                    w.condition(condition, &capture[0].scope)
                }),
                _ => {}
            }
            for (index, attachment) in query.attach.iter().enumerate() {
                let scope = Scope::new(attachment.unit.clone());
                self.at(&[F("attach"), I(index)], |w| {
                    for (index, field) in attachment.fields.iter().enumerate() {
                        w.at(&[F("fields"), I(index)], |w| w.field(field, &scope));
                    }
                    for (index, window) in attachment.windows.iter().enumerate() {
                        if let Window::Where(condition) = window {
                            w.at(&[F("windows"), I(index), F("where")], |w| {
                                w.condition(condition, &scope)
                            });
                        }
                    }
                });
            }
            for (index, transform) in query.transforms.iter().enumerate() {
                self.at(&[F("transforms"), I(index), F("kind")], |w| {
                    w.transform(transform, &capture[index], &capture[index + 1].scope)
                });
            }
        })
    }
    fn transform(&mut self, transform: &Transform, stage: &Stage, after: &Scope) {
        let scope = &stage.scope;
        let mut expressions = stage.expressions.iter();
        let mut projected = |w: &mut Self, rows: &Scope| {
            let nodes = expressions.next().unwrap();
            if !nodes.is_empty() {
                w.root(rows, nodes.clone());
            }
        };
        match &transform.kind {
            TransformKind::Where { condition } => {
                self.at(&[F("condition")], |w| w.condition(condition, scope))
            }
            TransformKind::Sort { keys } => {
                for (index, key) in keys.iter().enumerate() {
                    self.at(&[F("keys"), I(index), F("expression")], |w| {
                        if matches!(&key.expression, Expression::Field { name } if name == "rank")
                            && !w.parser.may_have_field(scope, "rank")
                        {
                            w.operand(
                                scope,
                                FieldInfo::new(
                                    Field {
                                        name: "rank".into(),
                                        kind: FieldKind::Number,
                                        ..Field::default()
                                    },
                                    Origin::Generated,
                                ),
                            );
                        } else {
                            w.expression(&key.expression, scope);
                        }
                    });
                }
            }
            TransformKind::Group { keys } | TransformKind::Fields { columns: keys } => {
                let field = if matches!(transform.kind, TransformKind::Group { .. }) {
                    "keys"
                } else {
                    "columns"
                };
                for index in 0..keys.len() {
                    self.at(&[F(field), I(index), F("expression")], |w| {
                        projected(w, scope)
                    });
                }
            }
            TransformKind::Aggregate { aggregates } => {
                let rows = scope.group_input.as_deref().unwrap_or(scope);
                for (index, aggregate) in aggregates.iter().enumerate() {
                    if let AggregateFunction::Share(condition) = &aggregate.function {
                        self.at(
                            &[F("aggregates"), I(index), F("function"), F("share")],
                            |w| w.condition(condition, rows),
                        );
                    }
                    for argument_index in 0..aggregate.arguments.len() {
                        self.at(
                            &[F("aggregates"), I(index), F("arguments"), I(argument_index)],
                            |w| projected(w, rows),
                        );
                    }
                }
            }
            TransformKind::Scope {
                condition: Some(condition),
                ..
            } => self.at(&[F("condition")], |w| w.condition(condition, after)),
            TransformKind::Combine { query, .. }
            | TransformKind::Join { query, .. }
            | TransformKind::Diff { query } => self.at(&[F("query")], |w| w.query(query)),
            TransformKind::Extension { arguments, .. } => {
                self.at(&[F("arguments")], |w| w.arguments(arguments, scope))
            }
            _ => {}
        }
    }
    fn condition(&mut self, condition: &Condition, scope: &Scope) {
        crate::depth::deeper(|| self.at(&[F("kind")], |w| w.condition_kind(condition, scope)))
    }
    fn condition_kind(&mut self, condition: &Condition, scope: &Scope) {
        match &condition.kind {
            ConditionKind::And { conditions } | ConditionKind::Or { conditions } => {
                for (index, condition) in conditions.iter().enumerate() {
                    self.at(&[F("conditions"), I(index)], |w| {
                        w.condition(condition, scope)
                    });
                }
            }
            ConditionKind::Not { condition } => {
                self.at(&[F("condition")], |w| w.condition(condition, scope))
            }
            ConditionKind::Match { field, .. } => self.at(&[F("field")], |w| w.field(field, scope)),
            ConditionKind::Since { field, .. } | ConditionKind::Until { field, .. } => {
                // Bounds still refer to the source's time after projection.
                self.at(&[F("field")], |w| match &scope.source {
                    SourceSchema::Output {
                        main_time: Some(info),
                    } => {
                        w.operand(scope, (**info).clone());
                    }
                    SourceSchema::Unit => w.field(field, &Scope::new(scope.unit.clone())),
                    _ => {}
                })
            }
            ConditionKind::Compare { left, right, .. } => {
                self.at(&[F("left")], |w| w.expression(left, scope));
                self.at(&[F("right")], |w| w.expression(right, scope));
            }
            ConditionKind::Between { left, .. } | ConditionKind::TimeRange { left, .. } => {
                self.at(&[F("left")], |w| w.expression(left, scope))
            }
            ConditionKind::In { left, query } => {
                self.at(&[F("left")], |w| w.expression(left, scope));
                self.at(&[F("query")], |w| w.query(query));
            }
            ConditionKind::Order {
                query,
                within,
                pick,
                ..
            } => {
                self.at(&[F("query")], |w| w.query(query));
                if let MatchChoice::FirstBy { keys } = pick {
                    let parser = self.parser;
                    let inner = &parser.inner_scopes[&parser.order_key(condition)];
                    let candidate = parser.match_scope(inner, within.as_ref());
                    for (index, key) in keys.iter().enumerate() {
                        self.at(&[F("pick"), F("keys"), I(index), F("expression")], |w| {
                            w.expression(&key.expression, &candidate)
                        });
                    }
                }
            }
            ConditionKind::Exists {
                unit,
                condition: Some(condition),
            }
            | ConditionKind::Count {
                unit,
                condition: Some(condition),
                ..
            } => self.at(&[F("condition")], |w| {
                w.condition(condition, &Scope::new(unit.clone()))
            }),
            ConditionKind::Sequence { unit, steps, .. } => {
                for (index, condition) in steps.iter().enumerate() {
                    self.at(&[F("steps"), I(index)], |w| {
                        w.condition(condition, &Scope::new(unit.clone()))
                    });
                }
            }
            ConditionKind::Extension { arguments, .. } => {
                self.at(&[F("arguments")], |w| w.arguments(arguments, scope))
            }
            _ => {}
        }
    }
    fn arguments(&mut self, arguments: &[ExtensionArgument], scope: &Scope) {
        crate::depth::deeper(|| {
            for (index, argument) in arguments.iter().enumerate() {
                self.at(&[I(index)], |w| match argument {
                    ExtensionArgument::Field(name) => w.at(&[F("field")], |w| w.field(name, scope)),
                    ExtensionArgument::Expression(expression) => {
                        w.at(&[F("expression")], |w| w.expression(expression, scope))
                    }
                    ExtensionArgument::Condition(condition) => {
                        w.at(&[F("condition")], |w| w.condition(condition, scope))
                    }
                    ExtensionArgument::Query(query) => w.at(&[F("query")], |w| w.query(query)),
                    ExtensionArgument::Optional(arguments) => {
                        w.at(&[F("optional")], |w| w.arguments(arguments, scope))
                    }
                    ExtensionArgument::List(arguments) => {
                        w.at(&[F("list")], |w| w.arguments(arguments, scope))
                    }
                    _ => {}
                });
            }
        })
    }
}

fn rewrite_path(path: &mut NodePath, queries: &[NodePath]) {
    if let [
        crate::scope::PathElement::Field(marker),
        crate::scope::PathElement::Index(index),
        tail @ ..,
    ] = path.0.as_slice()
        && marker == "$query"
    {
        let mut result = queries[*index].clone();
        result.0.extend_from_slice(tail);
        *path = result;
    }
}
// Resolve each original node once, even when several scope fields and
// operand addresses share it. The checker retains the captured graph
// throughout projection. Addresses never escape this pass.
struct Paths<'a> {
    queries: &'a [NodePath],
    fields: std::collections::HashMap<*const FieldResult, FieldInfo>,
}
impl Paths<'_> {
    fn resolve(&mut self, info: &mut FieldInfo) {
        // Leaves never contain query-relative paths.
        if matches!(
            info.origin,
            Origin::Catalog { .. } | Origin::Output { .. } | Origin::Generated
        ) {
            return;
        }
        let id = info.id();
        if let Some(known) = self.fields.get(&id) {
            *info = known.clone();
            return;
        }
        crate::depth::deeper(|| match info.origin_mut() {
            Origin::Group { operand, input } => {
                rewrite_path(operand, self.queries);
                self.resolve(input);
            }
            Origin::Aggregate { at, inputs, .. } => {
                rewrite_path(at, self.queries);
                for input in inputs {
                    self.resolve(input);
                }
            }
            Origin::Function { arguments, .. } => {
                for input in arguments {
                    self.resolve(input);
                }
            }
            Origin::Matched { input } => self.resolve(input),
            _ => {}
        });
        self.fields.insert(id, info.clone());
    }
}
