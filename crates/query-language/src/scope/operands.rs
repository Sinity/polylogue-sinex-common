//! Each written expression has one root path. Its inputs follow in preorder,
//! including unresolved steps that lead to a known result. A reference to an
//! earlier projection never descends into that projection's syntax.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedOperand<'a> {
    pub path: NodePath,
    pub unit: Option<&'a str>,
    pub result: &'a FieldInfo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperandRoot {
    pub path: NodePath,
    pub unit: Option<String>,
    pub nodes: Vec<OperandNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperandNode {
    pub step: Step,
    pub end: usize,
    pub result: Option<FieldInfo>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Root,
    Left,
    Right,
    Argument(usize),
}
impl Step {
    fn path(self) -> (&'static str, Option<usize>) {
        match self {
            Self::Root => unreachable!(),
            Self::Left => ("left", None),
            Self::Right => ("right", None),
            Self::Argument(index) => ("arguments", Some(index)),
        }
    }
}
impl OperandRoot {
    fn view<'a>(&'a self, path: &NodePath, result: &'a FieldInfo) -> TypedOperand<'a> {
        TypedOperand {
            path: path.clone(),
            unit: self.unit.as_deref(),
            result,
        }
    }
    fn lookup(&self, path: &NodePath) -> Option<TypedOperand<'_>> {
        let mut tail = path.0.strip_prefix(self.path.0.as_slice())?;
        let mut index = 0;
        while !tail.is_empty() {
            let end = self.nodes[index].end;
            index += 1;
            loop {
                if index >= end {
                    return None;
                }
                let node = &self.nodes[index];
                let (name, arg) = node.step.path();
                if let [PathElement::Field(field), rest @ ..] = tail
                    && name == field
                    && let Some(rest) = match arg {
                        Some(i) => rest.strip_prefix(&[PathElement::Index(i)]),
                        None => Some(rest),
                    }
                {
                    tail = rest;
                    break;
                }
                index = node.end;
            }
        }
        Some(self.view(path, self.nodes[index].result.as_ref()?))
    }
    fn operands(&self) -> impl Iterator<Item = TypedOperand<'_>> {
        let mut path = self.path.clone();
        let mut stack = Vec::new();
        self.nodes.iter().enumerate().filter_map(move |(i, node)| {
            while let Some(&(end, len)) = stack.last()
                && end == i
            {
                path.0.truncate(len);
                stack.pop();
            }
            if i > 0 {
                stack.push((node.end, path.0.len()));
                let (name, arg) = node.step.path();
                path.0.push(PathElement::Field(name.into()));
                if let Some(index) = arg {
                    path.0.push(PathElement::Index(index));
                }
            }
            Some(self.view(&path, node.result.as_ref()?))
        })
    }
}

impl Typing {
    /// All typed operands in syntax order, parent before inputs. A path is
    /// materialized only as the iterator reaches that operand.
    pub fn operands(&self) -> impl Iterator<Item = TypedOperand<'_>> {
        self.roots.iter().flat_map(OperandRoot::operands)
    }

    /// Find one address without expanding unrelated expressions.
    pub fn operand(&self, path: &NodePath) -> Option<TypedOperand<'_>> {
        self.roots.iter().find_map(|root| root.lookup(path))
    }
}
