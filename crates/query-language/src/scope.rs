//! Semantic scopes captured by binding, with paths into its returned syntax tree.
//!
//! These owned facts describe the language's declared types. Products retain
//! physical types (for example filesystem paths and refined JSON schemas) and
//! propagate them through the declared origins; they do not infer transforms again.
use crate::depth::deeper;
use crate::{
    ast::{AggregateFunction, Arithmetic},
    catalog::{Field, FieldKind, OutputSource},
};
use std::sync::Arc;

/// A structural address in the returned bound tree. Field names and array
/// indexes follow the AST, including enum payloads; byte spans are never keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodePath(pub Vec<PathElement>);
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PathElement {
    Field(String),
    Index(usize),
}
impl NodePath {
    pub fn field(&self, name: impl Into<String>) -> Self {
        let mut path = self.clone();
        path.0.push(PathElement::Field(name.into()));
        path
    }
    pub fn index(&self, index: usize) -> Self {
        let mut path = self.clone();
        path.0.push(PathElement::Index(index));
        path
    }
}
/// Products can preserve the selected physical input type for `Input(index)`. A fixed
/// result (count, average, a bucket label, etc.) uses the declared output kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeRule {
    Input(usize),
    Fixed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Catalog {
        unit: String,
        field: String,
    },
    Output {
        source: OutputSource,
        field: String,
    },
    Group {
        operand: NodePath,
        input: FieldInfo,
    },
    Function {
        name: String,
        arguments: Vec<FieldInfo>,
        rule: TypeRule,
    },
    Aggregate {
        at: NodePath,
        function: AggregateFunction,
        inputs: Vec<FieldInfo>,
        rule: TypeRule,
    },
    /// A field of an order relation's or join's inner row, reached as `match.F`.
    Matched {
        input: FieldInfo,
    },
    Generated,
}
/// A reference to one immutable result. Multiple uses of a projected field
/// share the same result, including all of its inputs.
#[derive(Clone)]
pub struct FieldInfo(Arc<FieldResult>);
#[derive(Clone)]
pub struct FieldResult {
    pub field: Field,
    pub origin: Origin,
}
impl std::ops::Deref for FieldInfo {
    type Target = FieldResult;
    fn deref(&self) -> &FieldResult {
        &self.0
    }
}
impl FieldInfo {
    pub(crate) fn new(field: Field, origin: Origin) -> Self {
        Self(Arc::new(FieldResult { field, origin }))
    }
    pub(crate) fn rename(&mut self, name: &str) {
        if self.field.name != name {
            Arc::make_mut(&mut self.0).field.name = name.into();
        }
    }
    pub(crate) fn id(&self) -> *const FieldResult {
        Arc::as_ptr(&self.0)
    }
    pub(crate) fn origin_mut(&mut self) -> &mut Origin {
        &mut Arc::make_mut(&mut self.0).origin
    }
}
// Borrow one step at a time for comparison and diagnostics. Recursively
// formatting or comparing both sides of every edge would unfold a DAG.
#[derive(Debug, PartialEq)]
enum Step<'a> {
    Leaf(&'a Origin),
    Group(&'a NodePath),
    Matched,
    Function(&'a str, TypeRule),
    Aggregate(&'a NodePath, &'a AggregateFunction, TypeRule),
}
impl Origin {
    fn step(&self) -> (Step<'_>, &[FieldInfo]) {
        match self {
            Self::Group { operand, input } => (Step::Group(operand), std::slice::from_ref(input)),
            Self::Matched { input } => (Step::Matched, std::slice::from_ref(input)),
            Self::Function {
                name,
                rule,
                arguments,
            } => (Step::Function(name, *rule), arguments),
            Self::Aggregate {
                at,
                function,
                rule,
                inputs,
            } => (Step::Aggregate(at, function, *rule), inputs),
            Self::Catalog { .. } | Self::Output { .. } | Self::Generated => (Step::Leaf(self), &[]),
        }
    }
}
impl Eq for FieldInfo {}
impl PartialEq for FieldInfo {
    fn eq(&self, other: &Self) -> bool {
        Comparison::default().field(self, other)
    }
}
// Keep one set of visited pairs for a whole snapshot, since successive
// scopes and written operands can all refer to the same lineage.
#[derive(Default)]
struct Comparison(std::collections::HashSet<(*const FieldResult, *const FieldResult)>);
impl Comparison {
    fn field(&mut self, left: &FieldInfo, right: &FieldInfo) -> bool {
        if left.id() == right.id() {
            return true;
        }
        let mut pending = vec![(left, right)];
        while let Some((a, b)) = pending.pop() {
            if a.id() == b.id() || !self.0.insert((a.id(), b.id())) {
                continue;
            }
            let (left, x) = a.origin.step();
            let (right, y) = b.origin.step();
            if a.field != b.field || left != right || x.len() != y.len() {
                return false;
            }
            pending.extend(x.iter().zip(y));
        }
        true
    }
    fn scope(&mut self, a: &Scope, b: &Scope) -> bool {
        a.unit == b.unit
            && a.match_units == b.match_units
            && (Arc::ptr_eq(&a.fields, &b.fields)
                || pairs(&a.fields, &b.fields, |x, y| self.field(x, y)))
    }
}
fn pairs<T>(a: &[T], b: &[T], mut equal: impl FnMut(&T, &T) -> bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| equal(x, y))
}
impl std::fmt::Debug for FieldInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (step, inputs) = self.origin.step();
        f.debug_struct("FieldInfo")
            .field("field", &self.field)
            .field("origin", &step)
            .field(
                "inputs",
                &inputs.iter().map(|i| &i.field.name).collect::<Vec<_>>(),
            )
            .finish()
    }
}
impl Drop for FieldResult {
    fn drop(&mut self) {
        if self.origin.step().1.is_empty() {
            return;
        }
        let origin = std::mem::replace(&mut self.origin, Origin::Generated);
        deeper(move || drop(origin));
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// Actual underlying row domain, not a saved name or a grouped alias.
    pub unit: Option<String>,
    pub fields: Arc<[FieldInfo]>,
    /// Eligible top-level match patterns, retained with the semantic relation.
    pub match_units: Option<Vec<String>>,
}
impl Scope {
    pub fn field(&self, name: &str) -> Option<&FieldInfo> {
        self.fields.iter().find(|f| f.field.name == name)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransformScope {
    pub before: Scope,
    pub after: Scope,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryScope {
    pub path: NodePath,
    pub source: Scope,
    pub transforms: Vec<TransformScope>,
}
mod operands;
pub use operands::{MissingOperand, TypedOperand};
pub(crate) use operands::{OperandNode, OperandRoot, Step as Input};

/// Associated only with the tree returned alongside it by shared binding.
/// Cloning this snapshot does not validate a modified syntax tree; bind again
/// after transformations or catalog/schema changes.
#[derive(Debug, Clone, Default, Eq)]
pub struct Typing {
    pub queries: Vec<QueryScope>,
    pub(crate) roots: Vec<OperandRoot>,
    /// Each root's position by its path, so a lookup walks the requested
    /// path's prefixes instead of every root.
    pub(crate) root_index: std::collections::BTreeMap<Vec<PathElement>, usize>,
}
impl PartialEq for Typing {
    fn eq(&self, other: &Self) -> bool {
        let mut comparison = Comparison::default();
        pairs(&self.queries, &other.queries, |a, b| {
            a.path == b.path
                && comparison.scope(&a.source, &b.source)
                && pairs(&a.transforms, &b.transforms, |x, y| {
                    comparison.scope(&x.before, &y.before) && comparison.scope(&x.after, &y.after)
                })
        }) && pairs(&self.roots, &other.roots, |a, b| {
            a.path == b.path
                && a.unit == b.unit
                && pairs(&a.nodes, &b.nodes, |x, y| {
                    x.step == y.step
                        && x.end == y.end
                        && match (&x.result, &y.result) {
                            (Some(l), Some(r)) => comparison.field(l, r),
                            (None, None) => true,
                            _ => false,
                        }
                })
        })
    }
}
impl Typing {
    pub(crate) fn new(queries: Vec<QueryScope>, roots: Vec<OperandRoot>) -> Self {
        let mut root_index = std::collections::BTreeMap::new();
        for (index, root) in roots.iter().enumerate() {
            root_index.entry(root.path.0.clone()).or_insert(index);
        }
        Self {
            queries,
            roots,
            root_index,
        }
    }
    pub fn query(&self, path: &NodePath) -> Option<&QueryScope> {
        self.queries.iter().find(|query| &query.path == path)
    }
}

/// One aggregate type rule shared by parsing and identity normalization.
pub(crate) fn aggregate_kind(
    function: &AggregateFunction,
    input: Option<&FieldKind>,
) -> (FieldKind, TypeRule) {
    match function {
        AggregateFunction::Count | AggregateFunction::CountDistinct => {
            (FieldKind::Integer, TypeRule::Fixed)
        }
        AggregateFunction::Avg => (
            match input {
                Some(FieldKind::Money) => FieldKind::Money,
                Some(FieldKind::Duration) => FieldKind::Duration,
                _ => FieldKind::Number,
            },
            TypeRule::Fixed,
        ),
        AggregateFunction::Covered => (
            match input {
                Some(FieldKind::Time) => FieldKind::Duration,
                Some(kind) => kind.clone(),
                None => FieldKind::Number,
            },
            TypeRule::Fixed,
        ),
        AggregateFunction::Correlation | AggregateFunction::Share(_) => {
            (FieldKind::Number, TypeRule::Fixed)
        }
        AggregateFunction::Histogram => (FieldKind::Json, TypeRule::Fixed),
        _ => (
            input.cloned().unwrap_or(FieldKind::Number),
            TypeRule::Input(0),
        ),
    }
}
/// The dimension of arithmetic over two kinds, or None when the dimensions do
/// not combine (money plus a duration, text times anything). A time minus a
/// time is a duration; money divided by a count is money. An undeclared
/// document value (`Json`) takes part and stays undeclared, for the product
/// to check against its physical type.
pub fn arithmetic_kind(
    operator: Arithmetic,
    left: &FieldKind,
    right: &FieldKind,
) -> Option<FieldKind> {
    crate::depth::deeper(|| {
        use FieldKind::*;
        let number = |k: &FieldKind| matches!(k, Integer | Number);
        if matches!(left, Json) || matches!(right, Json) {
            let usable =
                |k: &FieldKind| matches!(k, Json | Integer | Number | Money | Time | Duration);
            return (usable(left) && usable(right)).then_some(Json);
        }
        Some(match (operator, left, right) {
            (_, Integer, Integer) if operator != Arithmetic::Divide => Integer,
            (_, l, r) if number(l) && number(r) => Number,
            (Arithmetic::Add, Time, Duration) | (Arithmetic::Add, Duration, Time) => Time,
            (Arithmetic::Subtract, Time, Duration) => Time,
            (Arithmetic::Subtract, Time, Time) => Duration,
            (Arithmetic::Add | Arithmetic::Subtract, Duration, Duration) => Duration,
            (Arithmetic::Add | Arithmetic::Subtract, Money, Money) => Money,
            (Arithmetic::Multiply, Money, n) | (Arithmetic::Multiply, n, Money) if number(n) => {
                Money
            }
            (Arithmetic::Multiply, Duration, n) | (Arithmetic::Multiply, n, Duration)
                if number(n) =>
            {
                Duration
            }
            (Arithmetic::Divide, Money, n) if number(n) => Money,
            (Arithmetic::Divide, Duration, n) if number(n) => Duration,
            (Arithmetic::Divide, Money, Money) | (Arithmetic::Divide, Duration, Duration) => Number,
            _ => return None,
        })
    })
}
