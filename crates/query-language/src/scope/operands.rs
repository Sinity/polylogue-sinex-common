//! An expression's origin already owns the results of its inputs. Keep a
//! structural address only for the root, and one step per written descendant.
//! A field can itself originate in a function, and literals have a type but
//! no operand address, so the origin alone cannot tell us where to descend.
use super::*;
use crate::ast::Expression;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedOperand<'a> {
    pub path: NodePath,
    pub unit: Option<&'a str>,
    pub result: &'a FieldInfo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperandRoot {
    path: NodePath,
    unit: Option<String>,
    pub result: FieldInfo,
    children: Vec<Branch>,
}

// Preorder. A subtree occupies one slice, so lookup can skip it in one step.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Branch {
    input: Input,
    descendants: usize,
}

fn split(branches: &[Branch]) -> Option<(Input, &[Branch], &[Branch])> {
    let (first, rest) = branches.split_first()?;
    let (children, siblings) = rest.split_at(first.descendants);
    Some((first.input, children, siblings))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Left,
    Right,
    Argument(usize),
}

impl Input {
    fn result(self, parent: &FieldInfo) -> Option<&FieldInfo> {
        let Origin::Function { arguments, .. } = &parent.origin else {
            return None;
        };
        arguments.get(match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Argument(index) => index,
        })
    }

    fn path(self) -> (&'static str, Option<usize>) {
        match self {
            Self::Left => ("left", None),
            Self::Right => ("right", None),
            Self::Argument(index) => ("arguments", Some(index)),
        }
    }

    fn strip(self, path: &[PathElement]) -> Option<&[PathElement]> {
        let (name, index) = self.path();
        let [PathElement::Field(field), tail @ ..] = path else {
            return None;
        };
        if field != name {
            return None;
        }
        match index {
            None => Some(tail),
            Some(i) => tail.strip_prefix(&[PathElement::Index(i)]),
        }
    }
}

impl OperandRoot {
    pub(crate) fn new(path: NodePath, unit: Option<String>, result: FieldInfo) -> Self {
        Self {
            path,
            unit,
            result,
            children: Vec::new(),
        }
    }

    /// Completion can have a result for a function while one of its inputs
    /// is still unresolved. Its known arguments then need independent roots.
    pub(crate) fn include_inputs(&mut self, expression: &Expression) -> bool {
        if collect(expression, &self.result, &mut self.children) {
            true
        } else {
            self.children.clear();
            false
        }
    }

    fn view<'a>(&'a self, path: &NodePath, result: &'a FieldInfo) -> TypedOperand<'a> {
        TypedOperand {
            path: path.clone(),
            unit: self.unit.as_deref(),
            result,
        }
    }

    fn lookup(&self, path: &NodePath) -> Option<TypedOperand<'_>> {
        let mut tail = path.0.strip_prefix(self.path.0.as_slice())?;
        let mut result = &self.result;
        let mut branches = self.children.as_slice();
        while !tail.is_empty() {
            let (input, children, siblings) = split(branches)?;
            if let Some(rest) = input.strip(tail) {
                tail = rest;
                result = input.result(result)?;
                branches = children;
            } else {
                branches = siblings;
            }
        }
        Some(self.view(path, result))
    }

    fn descendants(&self) -> impl Iterator<Item = TypedOperand<'_>> {
        let mut path = self.path.clone();
        let mut stack = vec![(path.0.len(), &self.result, self.children.as_slice())];
        std::iter::from_fn(move || {
            loop {
                let (len, parent, remaining) = stack.last_mut()?;
                let Some((input, children, siblings)) = split(remaining) else {
                    stack.pop();
                    continue;
                };
                *remaining = siblings;
                let result = input.result(parent).expect("captured expression input");
                path.0.truncate(*len);
                let (field, index) = input.path();
                path.0.push(PathElement::Field(field.into()));
                if let Some(i) = index {
                    path.0.push(PathElement::Index(i));
                }
                stack.push((path.0.len(), result, children));
                return Some(self.view(&path, result));
            }
        })
    }
}

fn collect(expression: &Expression, info: &FieldInfo, children: &mut Vec<Branch>) -> bool {
    deeper(|| {
        let mut child = |input: Input, expr: &Expression| {
            if matches!(expr, Expression::Value { .. }) {
                return true;
            }
            let Some(result) = input.result(info) else {
                return false;
            };
            let index = children.len();
            children.push(Branch {
                input,
                descendants: 0,
            });
            let complete = collect(expr, result, children);
            children[index].descendants = children.len() - index - 1;
            complete
        };
        match expression {
            Expression::Arithmetic { left, right, .. } => {
                child(Input::Left, left) && child(Input::Right, right)
            }
            Expression::Function { name, arguments } if name != "random" => arguments
                .iter()
                .enumerate()
                .all(|(i, expr)| child(Input::Argument(i), expr)),
            _ => true,
        }
    })
}

impl Typing {
    /// All typed operands in syntax order, parent before inputs. A path is
    /// materialized only as the iterator reaches that operand.
    pub fn operands(&self) -> impl Iterator<Item = TypedOperand<'_>> {
        self.roots.iter().flat_map(|root| {
            std::iter::once(root.view(&root.path, &root.result)).chain(root.descendants())
        })
    }

    /// Find one address without expanding unrelated expressions.
    pub fn operand(&self, path: &NodePath) -> Option<TypedOperand<'_>> {
        self.roots.iter().find_map(|root| root.lookup(path))
    }
}
