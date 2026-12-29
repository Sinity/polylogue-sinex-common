//! The one type checker over the syntax tree. It owns the row scope a query
//! reads at each point, the rules that check a field, a value, a comparison,
//! a function call or a transform against that scope, and the scope each
//! transform leaves behind.
//!
//! The parser calls these rules on each node as soon as it has built it,
//! passing the byte position of the token the node came from, so its
//! refusals keep their place in the text. Binding walks a finished tree with
//! the same rules (`walk.rs`), placing a refusal at the start of the
//! condition, transform or attachment that holds it, since a tree carries
//! spans only on those nodes.
use crate::ast::*;
use crate::catalog::{Catalog, Field, FieldKind, OutputSource};
use crate::parse::{Pattern, closest, is_duration, is_literal, kind_name, patterns};
use crate::scope::{FieldInfo, Origin};
use crate::{Error, ErrorKind};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(crate) mod ranking;
pub(crate) mod typing;
mod walk;

/// A projection fixes names even when some of their types still depend on
/// a saved or kept source. Only unprojected sources can supply more names,
/// under their own prefix (empty for the source itself, `match.` for a join).
#[derive(Clone, Default)]
struct Columns {
    include_unit: bool,
    fields: BTreeMap<String, Option<FieldInfo>>,
    open: BTreeSet<String>,
}

impl Columns {
    fn insert(&mut self, name: String, mut info: Option<FieldInfo>) -> bool {
        if let Some(info) = &mut info {
            info.rename(&name);
        }
        self.fields.insert(name, info).is_none()
    }
    fn may_supply(&self, name: &str) -> bool {
        self.open
            .iter()
            .any(|prefix| name.len() > prefix.len() && name.starts_with(prefix))
    }
}

#[derive(Clone, PartialEq, Eq)]
enum SourceSchema {
    Unit,
    Output { main_time: Option<Arc<FieldInfo>> },
    Unresolved,
}

enum Lookup<'a> {
    Native(&'a Field),
    Column(&'a FieldInfo),
    Deferred,
    Missing,
}

/// The rows a query reads at one point, and the fields it shows there.
#[derive(Clone)]
pub(crate) struct Scope {
    pub unit: String,
    // Projection keeps the source's row identity even when its fields are hidden.
    // Grouping removes it even if the source has yet to be resolved.
    keeps_domain: bool,
    source: SourceSchema,
    columns: Arc<Columns>,
    pub bucketed: bool,
    pub group_input: Option<Arc<Scope>>,
    /// The step units of the relation's top-level `exists` and `seq`
    /// patterns, which `matches` expands; None when a saved or kept source
    /// hides them.
    pub patterns: Option<Vec<String>>,
}
impl Scope {
    pub fn new(unit: String) -> Self {
        Self {
            keeps_domain: true,
            unit,
            source: SourceSchema::Unit,
            columns: Arc::new(Columns {
                include_unit: true,
                ..Default::default()
            }),
            bucketed: false,
            group_input: None,
            patterns: Some(Vec::new()),
        }
    }
    fn unresolved(unit: String) -> Self {
        Self {
            source: SourceSchema::Unresolved,
            columns: Arc::new(Columns {
                open: BTreeSet::from([String::new()]),
                ..Default::default()
            }),
            ..Self::new(unit)
        }
    }
    fn insert(&mut self, name: String, info: Option<FieldInfo>) {
        Arc::make_mut(&mut self.columns).insert(name, info);
    }
    fn add(&mut self, field: Field, origin: Origin) {
        self.insert(field.name.clone(), Some(FieldInfo::new(field, origin)));
    }
}
/// Where an expression stands: the left side of a condition holds fields and
/// functions; a column or aggregate argument may also hold literals; inside a
/// function call a word that is not a field is a value (`month_day(today)`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Condition,
    Column,
    Argument,
}

fn star_pattern(value: &Value) -> Option<&str> {
    match value {
        Value::Scalar {
            text,
            quoted: false,
        } if text.contains('*') => Some(text),
        _ => None,
    }
}

pub(crate) struct Checker<'a> {
    pub catalog: &'a Catalog,
    /// The text being parsed; a refusal of a tree without text carries no
    /// corrected query.
    text: Option<&'a str>,
    pattern: fn(&str, &str) -> Pattern,
    pub captures: Vec<Vec<typing::Stage>>,
    pub query_stack: Vec<usize>,
    pub capture_types: bool,
    /// The final scope of each order relation's inner query, by
    /// [`Checker::order_key`].
    pub inner_scopes: BTreeMap<usize, Scope>,
    /// A tree built elsewhere may repeat spans, so binding keys order
    /// relations by node address; the tree stays in place from the walk to
    /// the typing projection.
    key_by_address: bool,
}

impl<'a> Checker<'a> {
    pub fn for_text(
        catalog: &'a Catalog,
        text: &'a str,
        capture_types: bool,
        pattern: fn(&str, &str) -> Pattern,
    ) -> Self {
        Self {
            catalog,
            text: Some(text),
            pattern,
            captures: Vec::new(),
            query_stack: Vec::new(),
            capture_types,
            inner_scopes: BTreeMap::new(),
            key_by_address: false,
        }
    }
    pub(crate) fn for_tree(catalog: &'a Catalog) -> Self {
        Self {
            catalog,
            text: None,
            pattern: |_, _| Pattern::Scalar,
            captures: Vec::new(),
            query_stack: Vec::new(),
            capture_types: true,
            inner_scopes: BTreeMap::new(),
            key_by_address: true,
        }
    }
    /// The key of an order relation's inner scope: its byte offset in parsed
    /// text, or its address in a bound tree.
    pub fn order_key(&self, condition: &Condition) -> usize {
        if self.key_by_address {
            std::ptr::from_ref(condition) as usize
        } else {
            condition.span.start
        }
    }
    /// The text with `span` replaced, when there is text.
    pub fn replace(&self, span: Span, value: &str) -> Option<String> {
        let text = self.text?;
        Some(format!(
            "{}{}{}",
            &text[..span.start],
            value,
            &text[span.end..]
        ))
    }
    /// A refusal naming the known names nearest to an unknown one; the nearest
    /// becomes the suggestion.
    pub(crate) fn near_miss(
        &self,
        word: &str,
        span: Span,
        message: String,
        kind: ErrorKind,
        names: Vec<&str>,
    ) -> Error {
        let nearest = closest(word, names.into_iter());
        let mut e = Error::new(kind, message, span.start).length(span.end - span.start);
        if let Some(fix) = nearest.first()
            && let Some(corrected) = self.replace(span, fix)
        {
            e = e.suggestion(corrected);
        }
        e.candidates(nearest)
    }
    pub(crate) fn unknown_unit(&self, word: &str, span: Span) -> Error {
        let names: Vec<&str> = self
            .catalog
            .units
            .iter()
            .map(|unit| unit.name.as_str())
            .collect();
        self.near_miss(
            word,
            span,
            format!("`{word}` is not a unit"),
            ErrorKind::InvalidQuery,
            names,
        )
    }

    /// The scope a relation starts in: an omitted nested source inherits the
    /// row domain, rather than the enclosing grouping/projection's visible
    /// output columns; a top-level one reads the default unit.
    pub fn relation_scope(&self, inherited: Option<&Scope>) -> Scope {
        match inherited {
            Some(parent) if self.catalog.unit(&parent.unit).is_none() => {
                Scope::unresolved(parent.unit.clone())
            }
            Some(parent) => Scope::new(parent.unit.clone()),
            None => Scope::new(self.catalog.default_unit.clone()),
        }
    }
    pub fn output_scope(&self, source: &mut Source, scope: &mut Scope) {
        let schema = self.catalog.source_output(source);
        let (unit, key, output) = match source {
            Source::Saved {
                name,
                arguments,
                output,
                ..
            } => (
                format!("query:{name}"),
                OutputSource::Saved {
                    name: name.clone(),
                    arguments: arguments.clone(),
                },
                output,
            ),
            Source::Result {
                reference,
                part,
                output,
                ..
            } => (
                reference.clone(),
                OutputSource::Result {
                    reference: reference.clone(),
                    part: *part,
                },
                output,
            ),
            Source::Unit { .. } => return,
        };
        let Some(schema) = schema else {
            *output = SourceColumns::Unknown;
            *scope = Scope::unresolved(unit);
            return;
        };
        *output = SourceColumns::Known;
        let mut columns = Columns::default();
        for field in &schema.fields {
            columns.insert(
                field.name.clone(),
                Some(FieldInfo::new(
                    field.clone(),
                    Origin::Output {
                        source: key.clone(),
                        field: field.name.clone(),
                    },
                )),
            );
        }
        let main_time = schema
            .main_time
            .as_ref()
            .and_then(|name| columns.fields.get(name)?.as_ref())
            .cloned()
            .map(Arc::new);
        *scope = Scope {
            source: SourceSchema::Output { main_time },
            keeps_domain: schema.unit.is_some(),
            columns: Arc::new(columns),
            ..Scope::new(schema.unit.clone().unwrap_or(unit))
        };
    }
    /// The step patterns a relation's source exposes to `matches`.
    pub(crate) fn source_patterns(&self, source: &Source) -> Option<Vec<String>> {
        match source {
            Source::Unit { condition, .. } => Some(patterns(condition.as_ref())),
            Source::Saved { condition, .. } => self
                .catalog
                .source_output(source)
                .and_then(|output| output.match_units.clone())
                .map(|mut inherited| {
                    inherited.extend(patterns(condition.as_ref()));
                    inherited
                }),
            Source::Result { .. } => None,
        }
    }
    fn lookup<'s>(&'s self, scope: &'s Scope, name: &str) -> Lookup<'s> {
        let columns = &scope.columns;
        if let Some(info) = columns.fields.get(name) {
            return info.as_ref().map_or(Lookup::Deferred, Lookup::Column);
        }
        if columns.include_unit
            && let Some(field) = self.catalog.field(&scope.unit, name)
        {
            return Lookup::Native(field);
        }
        if columns.may_supply(name) {
            Lookup::Deferred
        } else {
            Lookup::Missing
        }
    }
    pub(crate) fn scope_field<'s>(&'s self, scope: &'s Scope, name: &str) -> Option<&'s Field> {
        match self.lookup(scope, name) {
            Lookup::Native(field) => Some(field),
            Lookup::Column(info) => Some(&info.field),
            Lookup::Missing | Lookup::Deferred => None,
        }
    }
    pub fn main_time(&self, scope: &Scope) -> Option<String> {
        match &scope.source {
            SourceSchema::Output { main_time } => {
                main_time.as_ref().map(|time| time.field.name.clone())
            }
            SourceSchema::Unresolved => Some("$unknown_main_time".into()),
            SourceSchema::Unit if scope.keeps_domain => self
                .catalog
                .unit(&scope.unit)
                .and_then(|unit| unit.main_time.clone()),
            SourceSchema::Unit => None,
        }
    }
    /// `since:` and `until:` bound the scope's main time.
    pub fn time_bound(
        &self,
        scope: &Scope,
        until: bool,
        value: Value,
        position: usize,
    ) -> Result<ConditionKind, Error> {
        let field = self.main_time(scope).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidQuery,
                "this unit has no main time",
                position,
            )
        })?;
        Ok(if until {
            ConditionKind::Until { field, value }
        } else {
            ConditionKind::Since { field, value }
        })
    }
    /// The unit a `seq` inside `scope` steps through.
    pub fn sequence_unit(&self, scope: &Scope) -> String {
        self.catalog
            .unit(&scope.unit)
            .and_then(|unit| unit.sequence_unit.clone())
            .unwrap_or_else(|| scope.unit.clone())
    }
    pub(crate) fn may_have_field(&self, scope: &Scope, field: &str) -> bool {
        !matches!(self.lookup(scope, field), Lookup::Missing)
    }
    /// A word that is not a field reads as a value inside a function call,
    /// and anywhere when it is a literal.
    pub(crate) fn word(
        &self,
        scope: &Scope,
        word: String,
        place: Place,
        at: usize,
    ) -> Result<Expression, Error> {
        if self.may_have_field(scope, &word) {
            Ok(Expression::Field { name: word })
        } else if place == Place::Argument || is_literal(&word) {
            Ok(Expression::value(crate::parse::value_token(&word, false)))
        } else {
            Err(self.unknown_field(scope, &word, at))
        }
    }
    /// A word the catalog declares a reference reads as that reference;
    /// `field:value` does so only when the scope has no such field or the
    /// reference form overrides it.
    pub(crate) fn reads_as_reference(&self, scope: &Scope, word: &str) -> bool {
        self.catalog.is_reference(word)
            && word.split_once(':').is_none_or(|(field, _)| {
                self.scope_field(scope, field).is_none()
                    || self.catalog.reference_overrides_field(word)
            })
    }
    pub(crate) fn check_field(
        &self,
        scope: &Scope,
        field: &str,
        position: usize,
    ) -> Result<(), Error> {
        if self.may_have_field(scope, field) {
            Ok(())
        } else {
            Err(self.unknown_field(scope, field, position))
        }
    }
    fn unknown_field(&self, scope: &Scope, field: &str, position: usize) -> Error {
        let names: Vec<_> = self
            .visible_fields(scope)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let message = format!(
            "unknown {}field `{field}` on `{}`; fields: {}",
            if !scope.columns.include_unit {
                "grouped "
            } else {
                ""
            },
            scope.unit,
            names.join(", ")
        );
        self.near_miss(
            field,
            Span {
                start: position,
                end: position + field.len(),
            },
            message,
            ErrorKind::UnknownField,
            names,
        )
    }
    pub(crate) fn normalize_expression_value(
        &self,
        scope: &Scope,
        left: &Expression,
        value: &mut Value,
    ) {
        if let Expression::Field { name } = left {
            self.normalize_field_value(scope, name, value);
        }
    }
    pub(crate) fn normalize_field_value(&self, scope: &Scope, field: &str, value: &mut Value) {
        crate::depth::deeper(|| {
            if let Value::Set { values } = value {
                for value in values {
                    self.normalize_field_value(scope, field, value);
                }
                return;
            }
            if let Some(spec) = self.scope_field(scope, field)
                && let crate::catalog::UnknownRule::Word(word) = &spec.unknown
                && matches!(value,Value::Scalar{text,quoted:false} if text.eq_ignore_ascii_case(word))
            {
                *value = Value::Unknown;
            }
            if let Some(spec) = self.scope_field(scope, field)
                && let Value::Scalar { text, .. } = value
                && let Some(canonical) = spec
                    .values
                    .iter()
                    .find(|candidate| candidate.eq_ignore_ascii_case(text))
            {
                *text = canonical.clone();
            }
        })
    }
    pub fn check_value(
        &self,
        scope: &Scope,
        field: &str,
        value: &Value,
        position: usize,
    ) -> Result<(), Error> {
        crate::depth::deeper(|| {
            if let Value::Set { values } = value {
                for v in values {
                    self.check_value(scope, field, v, position)?;
                }
                return Ok(());
            }
            let Value::Scalar { text, .. } = value else {
                return Ok(());
            };
            let Some(spec) = self.scope_field(scope, field) else {
                return Ok(());
            };
            if !spec.values.is_empty() && !spec.values.iter().any(|v| v.eq_ignore_ascii_case(text))
            {
                let elsewhere = self.catalog.units_accepting(text);
                let mut message = format!(
                    "`{field}` on `{}` is one of: {}",
                    scope.unit,
                    spec.values.join(", ")
                );
                if !elsewhere.is_empty() {
                    message.push_str(&format!(
                        "; `{text}` is a value of {}",
                        elsewhere.join(", ")
                    ));
                }
                return Err(Error::new(ErrorKind::BadValue, message, position)
                    .candidates(spec.values.clone()));
            }
            let valid = match spec.kind {
                FieldKind::Integer => crate::number::is_integer(text),
                FieldKind::Number => crate::number::is_decimal(text),
                FieldKind::Bool => matches!(text.as_str(), "true" | "false"),
                _ => true,
            };
            if valid {
                Ok(())
            } else {
                Err(Error::new(
                    ErrorKind::BadValue,
                    format!("`{text}` is not a {:?} value for `{field}`", spec.kind),
                    position,
                ))
            }
        })
    }
    pub(crate) fn check_expression_value(
        &self,
        scope: &Scope,
        left: &Expression,
        value: &Value,
        position: usize,
    ) -> Result<(), Error> {
        if let Expression::Field { name } = left {
            return self.check_value(scope, name, value, position);
        }
        let left_kind = self.expression_kind(scope, left);
        let values = match value {
            Value::Set { values } => values.as_slice(),
            other => std::slice::from_ref(other),
        };
        for value in values {
            if matches!(value, Value::Scalar { .. }) {
                let right_kind =
                    typing::operand_kind(&Expression::value(value.clone()), &left_kind);
                self.check_comparable(&left_kind, &right_kind, position)?;
            }
        }
        Ok(())
    }
    /// Refuse a comparison whose two sides have different dimensions:
    /// `cost * 2 > 1h` compares money with a duration.
    pub(crate) fn check_comparable(
        &self,
        left: &FieldKind,
        right: &FieldKind,
        position: usize,
    ) -> Result<(), Error> {
        if typing::comparable(left, right) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorKind::InvalidQuery,
                format!(
                    "cannot compare {} with {}",
                    kind_name(left),
                    kind_name(right)
                ),
                position,
            ))
        }
    }
    /// `field:value`: the field is known, the value takes its canonical
    /// spelling and is one the field accepts.
    pub(crate) fn check_match(
        &self,
        scope: &Scope,
        field: &str,
        value: &mut Value,
        span: Span,
    ) -> Result<(), Error> {
        let start = span.start;
        self.check_field(scope, field, start)?;
        let values = match &*value {
            Value::Set { values } => values.as_slice(),
            scalar => std::slice::from_ref(scalar),
        };
        if let Some(text) = values.iter().find_map(star_pattern)
            && let Some(spec) = self.scope_field(scope, field)
            && spec.values.is_empty()
            && matches!(
                spec.kind,
                FieldKind::Text | FieldKind::Exact | FieldKind::Substring | FieldKind::Subtree
            )
        {
            use crate::format::quote;
            let literal = format!("{field}:{}", quote(text));
            let error = Error::new(
                ErrorKind::BadValue,
                format!("unquoted `*` in `{field}:` is ambiguous"),
                start,
            )
            .length(span.end.saturating_sub(start))
            .hint(format!("For a literal star write {literal}"));
            let target = match self.lookup(scope, field) {
                Lookup::Native(_) => (self.pattern)(&scope.unit, field),
                _ => Pattern::Scalar,
            };
            if matches!(target, Pattern::LiteralOnly) {
                return Err(error.hint(format!(
                    "This field does not support patterns. For a literal star write {literal}"
                )));
            }
            if self.text.is_none() {
                return Err(error);
            }
            let term = |value: &Value| {
                let Some(text) = star_pattern(value) else {
                    return format!("{field}:{}", crate::parse::value_surface(value));
                };
                // On a path ^ means a whole component, not a string prefix.
                let predicate = match text.strip_suffix('*') {
                    Some(prefix) if !prefix.contains('*') && spec.kind != FieldKind::Subtree => {
                        format!("{field} ^ {}", quote(prefix))
                    }
                    _ => format!("glob({field}, {}) = true", quote(text)),
                };
                match target {
                    Pattern::Exists(unit) => format!("exists {unit}({predicate})"),
                    _ => predicate,
                }
            };
            let predicate = match values {
                [only] => term(only),
                _ => format!(
                    "({})",
                    values.iter().map(term).collect::<Vec<_>>().join(" OR ")
                ),
            };
            return Err(error.suggestion(self.replace(span, &predicate).unwrap()));
        }
        self.normalize_field_value(scope, field, value);
        self.check_value(scope, field, value, start + field.len() + 1)
    }
    /// `left between from and to`.
    pub fn check_between(
        &self,
        scope: &Scope,
        left: &Expression,
        from: &mut Value,
        to: &mut Value,
        start: usize,
    ) -> Result<(), Error> {
        self.normalize_expression_value(scope, left, from);
        self.normalize_expression_value(scope, left, to);
        self.check_expression_value(scope, left, from, start)?;
        self.check_expression_value(scope, left, to, start)
    }
    /// `left OP value`, the comparison `span` covers.
    pub(crate) fn check_compare_value(
        &self,
        scope: &Scope,
        left: &Expression,
        op: Op,
        value: &mut Value,
        span: Span,
    ) -> Result<(), Error> {
        self.normalize_expression_value(scope, left, value);
        if let Expression::Field { name } = left
            && self
                .scope_field(scope, name)
                .is_some_and(|f| f.kind == FieldKind::Time)
            && matches!(op, Op::Lt | Op::Le | Op::Gt | Op::Ge)
            && matches!(&*value, Value::Scalar { text, quoted: false } if is_duration(text))
        {
            let duration = value.text().unwrap();
            let error = Error::new(
                ErrorKind::BadValue,
                "a bare duration is not a time instant; use since or a relative range",
                span.start,
            );
            return Err(
                match self.replace(span, &format!("{name} in last {duration}")) {
                    Some(corrected) => error.suggestion(corrected),
                    None => error,
                },
            );
        }
        self.check_expression_value(scope, left, value, span.start)
    }
    /// `left OP right` where the right side is an expression.
    pub(crate) fn check_compare_expressions(
        &self,
        scope: &Scope,
        left: &Expression,
        right: &Expression,
        position: usize,
    ) -> Result<(), Error> {
        self.check_comparable(
            &self.expression_kind(scope, left),
            &self.expression_kind(scope, right),
            position,
        )
    }
    /// A call of a declared function: its argument count, the kinds its
    /// arguments take, and for `case_eq` its compared value.
    pub(crate) fn check_function(
        &self,
        scope: &Scope,
        function: &crate::catalog::Function,
        arguments: &mut [Expression],
        kinds: &[FieldKind],
        at: usize,
    ) -> Result<FieldKind, Error> {
        if arguments.len() != function.arguments {
            return Err(Error::new(
                ErrorKind::BadValue,
                format!(
                    "`{}` takes {} argument{}",
                    function.name,
                    function.arguments,
                    if function.arguments == 1 { "" } else { "s" }
                ),
                at,
            ));
        }
        if function.name == "abs"
            && !matches!(
                kinds[0],
                FieldKind::Integer
                    | FieldKind::Number
                    | FieldKind::Money
                    | FieldKind::Duration
                    | FieldKind::Json
            )
            && !matches!(
                &arguments[0],
                Expression::Value {
                    value: Value::Unknown
                }
            )
        {
            return Err(Error::new(
                ErrorKind::BadValue,
                "abs takes a linear number, money or duration",
                at,
            ));
        }
        if matches!(function.name.as_str(), "glob" | "text") {
            for kind in kinds {
                if !matches!(
                    kind,
                    FieldKind::Text
                        | FieldKind::Exact
                        | FieldKind::Substring
                        | FieldKind::Words
                        | FieldKind::Subtree
                        | FieldKind::Reference
                        | FieldKind::Json
                ) {
                    return Err(Error::new(
                        ErrorKind::BadValue,
                        format!("{} takes text values", function.name),
                        at,
                    ));
                }
            }
        }
        if function.name == "case_eq" {
            let (first, rest) = arguments.split_at_mut(1);
            let (left, right) = (&mut first[0], &mut rest[0]);
            match (left, right) {
                (left, Expression::Value { value }) => {
                    self.normalize_expression_value(scope, left, value);
                    self.check_expression_value(scope, left, value, at)?;
                }
                (Expression::Value { value }, right) => {
                    self.normalize_expression_value(scope, right, value);
                    self.check_expression_value(scope, right, value, at)?;
                }
                _ => {}
            }
            let left = &arguments[0];
            let right = &arguments[1];
            let left_kind = self.expression_kind(scope, left);
            let right_kind = self.expression_kind(scope, right);
            let contextual = |expression: &Expression, own: &FieldKind, other: &FieldKind| {
                if let Expression::Value { value } = expression {
                    if matches!(value, Value::Unknown) {
                        FieldKind::Json
                    } else if matches!(
                        other,
                        FieldKind::Text
                            | FieldKind::Reference
                            | FieldKind::Bool
                            | FieldKind::Json
                            | FieldKind::List(_)
                    ) {
                        other.clone()
                    } else {
                        typing::operand_kind(expression, other)
                    }
                } else {
                    own.clone()
                }
            };
            self.check_comparable(
                &contextual(left, &left_kind, &right_kind),
                &contextual(right, &right_kind, &left_kind),
                at,
            )?;
        }
        Ok(match typing::function_rule(&function.name) {
            crate::scope::TypeRule::Input(i) => kinds[i].clone(),
            crate::scope::TypeRule::Fixed if function.name == "random" => FieldKind::Number,
            crate::scope::TypeRule::Fixed => function.result.clone(),
        })
    }

    pub fn order_scope(&self, unit: &str) -> Option<String> {
        self.catalog
            .unit(unit)
            .and_then(|unit| unit.order_scope.clone())
    }
    pub(crate) fn require_order_scope(&self, unit: &str, at: usize) -> Result<String, Error> {
        if self.catalog.unit(unit).is_none() {
            return Ok(String::new());
        }
        self.order_scope(unit).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidQuery,
                format!("`{unit}` has no order scope; steps count positions in one, so use a time distance"),
                at,
            )
        })
    }
    /// The options of an order relation between the `outer` rows and the
    /// `inner` query's rows: a distance where one is needed, and steps only
    /// within one order scope.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_order_options(
        &self,
        relation: OrderRelation,
        outer: &Scope,
        inner: &Scope,
        within: Option<&Distance>,
        at: TimePoint,
        order_scope: Option<&str>,
        start: usize,
    ) -> Result<(), Error> {
        if relation == OrderRelation::Near && within.is_none() {
            return Err(Error::new(
                ErrorKind::InvalidQuery,
                "near needs a distance: `within 5m` or `within 3 steps`",
                start,
            ));
        }
        if matches!(within, Some(Distance::Steps { .. })) {
            if !relation.measures_steps() {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    format!(
                        "{} compares times; steps measure positions",
                        relation.name()
                    ),
                    start,
                ));
            }
            if at != TimePoint::When {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    "at chooses a time point; steps count positions",
                    start,
                ));
            }
            let declared = self.require_order_scope(&outer.unit, start)?;
            let inner_scope = self.order_scope(&inner.unit);
            if !declared.is_empty()
                && self.catalog.unit(&inner.unit).is_some()
                && inner_scope.as_deref() != Some(declared.as_str())
            {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    format!(
                        "`{}` steps in `{declared}` and `{}` in {}; steps never cross order scopes",
                        outer.unit,
                        inner.unit,
                        inner_scope.map_or("none".to_string(), |scope| format!("`{scope}`"))
                    ),
                    start,
                ));
            }
            if let Some(named) = order_scope
                && !declared.is_empty()
                && named != declared
            {
                return Err(Error::new(
                    ErrorKind::BadValue,
                    format!("`{}` steps in `{declared}`, not `{named}`", outer.unit),
                    start,
                ));
            }
        }
        Ok(())
    }
    /// The rows an order relation's `pick first by` keys read: the inner
    /// query's rows and the match's own fields.
    pub(crate) fn match_scope(&self, inner: &Scope, within: Option<&Distance>) -> Scope {
        let mut candidate = inner.clone();
        for (name, kind) in [
            ("match.id", FieldKind::Reference),
            ("match.coarse", FieldKind::Bool),
            (
                crate::catalog::MATCH_DISTANCE,
                if matches!(within, Some(Distance::Steps { .. })) {
                    FieldKind::Integer
                } else {
                    FieldKind::Duration
                },
            ),
        ] {
            candidate.add(
                Field {
                    name: name.into(),
                    kind,
                    ..Field::default()
                },
                Origin::Generated,
            );
        }
        candidate
    }
    /// One top-level order relation in a relation's condition exposes its
    /// nearest inner row as `match.F` and the signed distance as `match.distance`.
    pub(crate) fn expose_order_match(&self, scope: &mut Scope, condition: &Condition) {
        if let Some(order) = condition.exposed_order()
            && let ConditionKind::Order { within, .. } = &order.kind
            && let Some(inner) = self.inner_scopes.get(&self.order_key(order))
        {
            self.expose_inner(scope, inner, within.as_ref());
        }
    }
    pub(crate) fn expose_inner(&self, scope: &mut Scope, inner: &Scope, within: Option<&Distance>) {
        self.expose_columns(scope, inner, crate::catalog::MATCH_PREFIX, |info| {
            Origin::Matched { input: info }
        });
        if let Some(within) = within {
            scope.add(
                Field {
                    name: crate::catalog::MATCH_DISTANCE.into(),
                    kind: match within {
                        Distance::Steps { .. } => FieldKind::Integer,
                        Distance::Time { .. } => FieldKind::Duration,
                    },
                    ..Field::default()
                },
                Origin::Generated,
            );
        }
    }
    fn expose_columns(
        &self,
        scope: &mut Scope,
        inner: &Scope,
        prefix: &str,
        origin: impl Fn(FieldInfo) -> Origin,
    ) {
        for open in &inner.columns.open {
            let prefix = format!("{prefix}{open}");
            // An inner column can shadow a previous match with the same name.
            let columns = Arc::make_mut(&mut scope.columns);
            for (name, info) in &mut columns.fields {
                if name.starts_with(&prefix) {
                    *info = None;
                }
            }
            columns.open.insert(prefix);
        }
        for (name, info) in self.visible(inner) {
            scope.insert(
                format!("{prefix}{name}"),
                info.map(|info| FieldInfo::new(info.field.clone(), origin(info))),
            );
        }
    }

    /// `| where C`: its top-level patterns and order match join the scope.
    pub(crate) fn where_scope(&self, scope: &mut Scope, condition: &Condition) {
        if let Some(known) = &mut scope.patterns {
            known.extend(patterns(Some(condition)));
        }
        self.expose_order_match(scope, condition);
    }
    /// After `| UNIT where C`: the condition's patterns and order match.
    pub(crate) fn unit_condition_scope(&self, scope: &mut Scope, condition: Option<&Condition>) {
        scope.patterns = Some(patterns(condition));
        if let Some(condition) = condition {
            self.expose_order_match(scope, condition);
        }
    }
    /// `| group by K, …`: one row per key, showing the keys and `count`.
    pub(crate) fn group_scope(&mut self, scope: &mut Scope, keys: &[Column]) {
        let rows = scope.clone();
        scope.columns = Arc::default();
        for (index, key) in keys.iter().enumerate() {
            let info = self.expression_info(&rows, &key.expression);
            scope.insert(
                key.column(),
                info.map(|input| {
                    FieldInfo::new(
                        input.field.clone(),
                        Origin::Group {
                            operand: self.transform_path().field("keys").index(index),
                            input,
                        },
                    )
                }),
            );
        }
        scope.add(
            Field {
                name: "count".into(),
                kind: FieldKind::Integer,
                ..Field::default()
            },
            Origin::Aggregate {
                at: self.transform_path(),
                function: AggregateFunction::Count,
                inputs: Vec::new(),
                rule: crate::scope::TypeRule::Fixed,
            },
        );
        scope.group_input = Some(Arc::new(rows));
        scope.bucketed = keys.iter().any(|key| {
            matches!(&key.expression, Expression::Function { name, .. }
                if crate::catalog::TIME_BUCKETS.contains(&name.as_str()))
        });
        scope.patterns = Some(Vec::new());
    }
    /// `| first N` reads the rows a grouping was built from.
    pub fn first_scope(&self, scope: &mut Scope) {
        if let Some(input) = scope.group_input.take() {
            *scope = (*input).clone();
        }
    }
    /// `| fill` after a time-bucket grouping adds each bucket's coverage.
    pub(crate) fn fill_scope(&self, scope: &mut Scope, position: usize) -> Result<(), Error> {
        if !scope.bucketed {
            return Err(Error::new(
                ErrorKind::InvalidQuery,
                "fill follows a group by a time bucket",
                position,
            ));
        }
        scope.add(
            Field {
                name: crate::coverage::STATE_FIELD.into(),
                kind: FieldKind::Exact,
                values: crate::coverage::CoverageState::STATES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                ..Field::default()
            },
            Origin::Generated,
        );
        scope.add(
            Field {
                name: crate::coverage::DETAIL_FIELD.into(),
                kind: FieldKind::Text,
                ..Field::default()
            },
            Origin::Generated,
        );
        Ok(())
    }
    /// `| fields C, …` shows exactly the named columns.
    pub(crate) fn fields_scope(
        &mut self,
        scope: &mut Scope,
        columns: &[Column],
        start: usize,
    ) -> Result<(), Error> {
        let mut projected = Columns::default();
        for column in columns {
            let name = column.column();
            let info = self.expression_info(scope, &column.expression);
            if !projected.insert(name.clone(), info) {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    format!("two columns are named `{name}`"),
                    start,
                ));
            }
        }
        scope.columns = Arc::new(projected);
        Ok(())
    }
    /// `| union (Q)` and the other combinations need comparable rows.
    pub(crate) fn check_combination(
        &self,
        scope: &Scope,
        inner: &Scope,
        how: Combination,
        start: usize,
    ) -> Result<(), Error> {
        // Membership-only operations keep the left values. Native
        // identity survives projection, so visible columns need not match.
        let domain = |rows: &Scope| self.catalog.unit(&rows.unit).map(|unit| &unit.name);
        let native_membership = matches!(how, Combination::Intersect | Combination::Except)
            && scope.keeps_domain
            && inner.keeps_domain
            && (scope.source == SourceSchema::Unresolved
                || inner.source == SourceSchema::Unresolved
                || domain(scope) == domain(inner));
        if how != Combination::Fuse && !native_membership {
            let word = match how {
                Combination::Union => "union",
                Combination::Intersect => "intersect",
                Combination::Except => "except",
                Combination::Fuse => "fuse",
            };
            self.check_same_rows(scope, inner, word, start)?;
        }
        Ok(())
    }
    /// `| diff (Q)`: rows of one kind, each with its change, the fields whose
    /// values changed, and its ranks.
    pub(crate) fn diff_scope(
        &self,
        scope: &mut Scope,
        inner: &Scope,
        start: usize,
    ) -> Result<(), Error> {
        self.check_same_rows(scope, inner, "diff", start)?;
        scope.add(
            Field {
                name: "change".into(),
                kind: FieldKind::Exact,
                values: crate::diff::ChangeKind::NAMES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                ..Field::default()
            },
            Origin::Generated,
        );
        scope.add(
            Field {
                name: crate::diff::CHANGED_FIELDS.into(),
                ..Field::default()
            },
            Origin::Generated,
        );
        for name in ["old_rank", "new_rank"] {
            scope.add(
                Field {
                    name: name.into(),
                    kind: FieldKind::Integer,
                    ..Field::default()
                },
                Origin::Generated,
            );
        }
        Ok(())
    }
    /// Set algebra and diff need rows of one unit, or identical projected types.
    fn check_same_rows(
        &self,
        outer: &Scope,
        inner: &Scope,
        word: &str,
        at: usize,
    ) -> Result<(), Error> {
        let compatible = |left: &Columns, right: &Columns| {
            left.fields
                .iter()
                .all(|(name, info)| match right.fields.get(name) {
                    None => right.may_supply(name),
                    Some(other) => info
                        .as_ref()
                        .zip(other.as_ref())
                        .is_none_or(|(a, b)| self.same_projected_type(&a.field, &b.field)),
                })
        };
        let same = match (outer.columns.include_unit, inner.columns.include_unit) {
            (false, false) => {
                compatible(&outer.columns, &inner.columns)
                    && compatible(&inner.columns, &outer.columns)
            }
            (true, true) => {
                self.catalog.unit(&outer.unit).map(|u| &u.name)
                    == self.catalog.unit(&inner.unit).map(|u| &u.name)
            }
            _ => outer.columns.open.contains("") || inner.columns.open.contains(""),
        };
        if same {
            return Ok(());
        }
        let error = Error::new(
            ErrorKind::InvalidQuery,
            format!(
                "{word} needs rows of one unit or the same projected fields and types; project both sides with `| fields …`"
            ),
            at,
        );
        // A projected reference alone does not preserve native membership.
        let target = &self.catalog.default_unit;
        let reaches = |scope: &Scope| {
            scope.columns.include_unit
                && (scope.unit == *target
                    || self.catalog.unit(&scope.unit).is_some_and(|unit| {
                        unit.fields.iter().any(|field| {
                            field.kind == FieldKind::Reference
                                && field.unit.as_ref() == Some(target)
                        })
                    }))
        };
        if reaches(outer) && reaches(inner) {
            return Err(error.hint(format!("To compare {target}, append `| {target}` to each operand that selects another unit.")));
        }
        Err(error)
    }
    fn same_projected_type(&self, left: &Field, right: &Field) -> bool {
        if left.kind != right.kind
            || left.values.iter().collect::<BTreeSet<_>>()
                != right.values.iter().collect::<BTreeSet<_>>()
        {
            return false;
        }
        let same_unknown = match (&left.unknown, &right.unknown) {
            (crate::catalog::UnknownRule::Word(left), crate::catalog::UnknownRule::Word(right)) => {
                left.eq_ignore_ascii_case(right)
            }
            (left, right) => left == right,
        };
        if !same_unknown {
            return false;
        }
        let mut kind = &left.kind;
        while let FieldKind::List(element) = kind {
            kind = element;
        }
        if *kind == FieldKind::Reference {
            let target = |field: &Field| {
                field.unit.as_deref().map(|name| {
                    self.catalog
                        .unit(name)
                        .map_or_else(|| name.to_string(), |unit| unit.name.clone())
                })
            };
            return target(left) == target(right);
        }
        true
    }
    /// One row per step of each match: `parent`, `match`, `position`, `step`,
    /// and the step row's fields as `step.F`.
    pub(crate) fn matches_scope(&self, scope: &mut Scope, start: usize) -> Result<(), Error> {
        let unit = match scope.patterns.as_deref() {
            Some([unit]) => Some(unit.clone()),
            Some([]) => {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    "matches needs one top-level exists or seq",
                    start,
                ));
            }
            Some(patterns) => {
                return Err(Error::new(
                    ErrorKind::Ambiguous,
                    format!(
                        "matches needs exactly one top-level exists or seq; this relation has {}",
                        patterns.len()
                    ),
                    start,
                ));
            }
            None if scope.source == SourceSchema::Unresolved => None,
            None => {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    "matches expands an exists or seq written in this query; a saved or kept source hides its own",
                    start,
                ));
            }
        };
        let parent_rows = scope.clone();
        *scope = Scope::new("$matches".into());
        scope.columns = Arc::default();
        for name in ["match", "position"] {
            scope.add(
                Field {
                    name: name.into(),
                    kind: FieldKind::Integer,
                    ..Default::default()
                },
                Origin::Generated,
            );
        }
        self.expose_columns(scope, &parent_rows, "parent.", |info| info.origin.clone());
        if let Some(unit) = unit {
            for (name, target) in [("parent", parent_rows.unit), ("step", unit.clone())] {
                scope.add(
                    Field {
                        name: name.into(),
                        kind: FieldKind::Reference,
                        unit: Some(target),
                        ..Field::default()
                    },
                    Origin::Generated,
                );
            }
            self.expose_columns(scope, &Scope::new(unit), "step.", |info| {
                info.origin.clone()
            });
        } else {
            // The step unit and the reference targets depend on the saved pattern.
            scope.insert("parent".into(), None);
            scope.insert("step".into(), None);
            Arc::make_mut(&mut scope.columns)
                .open
                .insert("step.".into());
        }
        Ok(())
    }
    /// `| agg A, …` starts: returns the rows the aggregates read, and leaves
    /// an ungrouped scope with no columns until each aggregate adds its own.
    pub(crate) fn begin_aggregates(&self, scope: &mut Scope) -> Scope {
        let grouped = scope.group_input.is_some();
        let rows = scope
            .group_input
            .take()
            .map(|rows| (*rows).clone())
            .unwrap_or_else(|| scope.clone());
        if !grouped {
            scope.columns = Arc::default();
        }
        rows
    }
    /// An aggregate's operands: how many expressions it takes, for `covered`
    /// an interval of one kind, and for `share` a condition on the row alone.
    pub(crate) fn check_aggregate_arguments(
        &self,
        rows: &Scope,
        function: &AggregateFunction,
        arguments: &[Expression],
        at: usize,
    ) -> Result<(), Error> {
        if !function.arguments().contains(&arguments.len()) {
            let range = function.arguments();
            return Err(Error::new(
                ErrorKind::BadValue,
                format!(
                    "`{}` takes {} argument{}",
                    function.name(),
                    range.end(),
                    if *range.end() == 1 { "" } else { "s" }
                ),
                at,
            ));
        }
        if let AggregateFunction::Share(condition) = function {
            check_row_condition(condition)?;
        }
        if matches!(function, AggregateFunction::Sum | AggregateFunction::Avg)
            && let Some(kind) = arguments.first().and_then(|a| self.declared_kind(rows, a))
            && matches!(
                kind,
                FieldKind::Text
                    | FieldKind::Exact
                    | FieldKind::Substring
                    | FieldKind::Words
                    | FieldKind::Subtree
                    | FieldKind::Reference
                    | FieldKind::List(_)
            )
        {
            return Err(Error::new(
                ErrorKind::InvalidQuery,
                format!(
                    "{} takes numbers, not {}",
                    function.name(),
                    kind_name(&kind)
                ),
                at,
            ));
        }
        if *function == AggregateFunction::Covered {
            let mut kinds = arguments.iter().filter_map(|a| self.declared_kind(rows, a));
            let interval = |k: &FieldKind| {
                matches!(
                    k,
                    FieldKind::Time
                        | FieldKind::Integer
                        | FieldKind::Number
                        | FieldKind::Duration
                        | FieldKind::Json
                )
            };
            if let Some(first) = kinds.next()
                && (!interval(&first) || kinds.any(|kind| kind != first))
            {
                return Err(Error::new(
                    ErrorKind::InvalidQuery,
                    "covered takes a start and an end of one time or number kind",
                    at,
                ));
            }
        }
        Ok(())
    }
    /// The aggregate at `index` adds its column.
    pub(crate) fn add_aggregate(
        &mut self,
        scope: &mut Scope,
        rows: &Scope,
        aggregate: &Aggregate,
        earlier: &[Aggregate],
        at: usize,
    ) -> Result<(), Error> {
        check_share_column(aggregate, earlier, at)?;
        let inputs = aggregate
            .arguments
            .iter()
            .map(|argument| self.expression_info(rows, argument))
            .collect();
        let info = self.aggregate_info(
            aggregate,
            inputs,
            self.transform_path()
                .field("aggregates")
                .index(earlier.len()),
        );
        scope.insert(aggregate.column(), info);
        Ok(())
    }
    /// What every transform leaves: grouping and aggregation have no native
    /// row domain, and only they keep the rows a grouping was built from.
    pub(crate) fn finish_transform(&self, scope: &mut Scope, kind: &TransformKind) {
        if matches!(
            kind,
            TransformKind::Group { .. } | TransformKind::Aggregate { .. }
        ) {
            scope.keeps_domain = false;
        }
        if matches!(
            kind,
            TransformKind::Group { .. }
                | TransformKind::Aggregate { .. }
                | TransformKind::Join { .. }
                | TransformKind::Diff { .. }
        ) {
            scope.patterns = Some(Vec::new());
        }
        if !matches!(
            kind,
            TransformKind::Group { .. } | TransformKind::Aggregate { .. }
        ) {
            scope.group_input = None;
        }
    }
}
/// The column of a share does not name its condition, so two shares, or a
/// share and an aggregate called `share`, could take each other's place.
fn check_share_column(
    aggregate: &Aggregate,
    earlier: &[Aggregate],
    at: usize,
) -> Result<(), Error> {
    let is_share = |a: &Aggregate| matches!(a.function, AggregateFunction::Share(_));
    let column = aggregate.column();
    if earlier
        .iter()
        .any(|other| other.column() == column && (is_share(aggregate) || is_share(other)))
    {
        return Err(Error::new(
            ErrorKind::InvalidQuery,
            format!("a share and another aggregate are both called `{column}`"),
            at,
        )
        .hint("name each one, as in share(errors = 0) as clean"));
    }
    Ok(())
}
/// `share(C)` tests each input row by its own fields. A condition that reads
/// other rows, searches or ranks is refused where it stands.
fn check_row_condition(condition: &Condition) -> Result<(), Error> {
    crate::depth::deeper(|| {
        let refused = match &condition.kind {
            ConditionKind::And { conditions } | ConditionKind::Or { conditions } => {
                return conditions.iter().try_for_each(check_row_condition);
            }
            ConditionKind::Not { condition } => return check_row_condition(condition),
            ConditionKind::Match { .. }
            | ConditionKind::Compare { .. }
            | ConditionKind::Since { .. }
            | ConditionKind::Until { .. }
            | ConditionKind::Between { .. }
            | ConditionKind::TimeRange { .. } => return Ok(()),
            ConditionKind::In { .. } => "`in (QUERY)`",
            ConditionKind::Text { .. } => "a search term",
            ConditionKind::Reference { .. } => "a reference",
            ConditionKind::Rank { list, .. } => list.name(),
            ConditionKind::Exists { .. } => "`exists`",
            ConditionKind::Count { .. } => "`count(UNIT)`",
            ConditionKind::Saved { .. } => "a saved query",
            ConditionKind::Sequence { .. } => "`seq`",
            ConditionKind::Order { relation, .. } => relation.name(),
            ConditionKind::Extension { name, .. } => name,
        };
        Err(Error::new(
            ErrorKind::InvalidQuery,
            format!("share tests fields of the row itself and cannot hold {refused}"),
            condition.span.start,
        )
        .length(condition.span.end.saturating_sub(condition.span.start))
        .hint("compare fields, as in share(cost > 1 AND errors = 0)"))
    })
}
