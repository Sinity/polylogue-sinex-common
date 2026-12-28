//! Canonical query identity. Paging and resolved clocks never enter this form.
use crate::{Error, ErrorKind, ast::Query, catalog::Catalog};
mod encoding;
mod scalars;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct QueryId(pub [u8; 32]);
impl std::fmt::Display for QueryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Resolve product references and saved names to stored identities before calling.
/// Relative time expressions deliberately remain expressions.
pub fn normal_form(query: &Query, catalog: &Catalog) -> Result<Value, Error> {
    let mut query = query.clone();
    scalars::canonicalize(&mut query, catalog)?;
    let mut value = encoding::query(&query);
    normalize(&mut value);
    Ok(value)
}

/// Parameter declarations are part of a saved query's identity, names are not.
pub fn query_id(
    query: &Query,
    catalog: &Catalog,
    parameters: &BTreeMap<String, String>,
) -> Result<QueryId, Error> {
    let form = normal_form(query, catalog)?;
    let id = query_id_from_normal_form(&form, parameters);
    crate::depth::json::drop(form);
    id
}

/// Validate and hash a stored canonical form without reconstructing product catalogs.
/// The form must come from [`normal_form`], after resolving product identities.
/// Object insertion order is immaterial; parameter declarations remain part of identity.
pub fn query_id_from_normal_form(
    normal_form: &Value,
    parameters: &BTreeMap<String, String>,
) -> Result<QueryId, Error> {
    use crate::depth::json;
    let mut canonical_form = json::clone(normal_form);
    normalize(&mut canonical_form);
    let canonical = (json::equal(&canonical_form, normal_form) && canonical_form.is_object())
        .then(|| canonical_json::canonical_json(&(json::Deep(&canonical_form), parameters)));
    json::drop(canonical_form);
    let Some(canonical) = canonical else {
        return Err(Error::new(
            ErrorKind::InvalidQuery,
            "stored query is not in canonical normal form",
            0,
        ));
    };
    let canonical = canonical.map_err(serialization)?;
    Ok(QueryId(*blake3::hash(&canonical).as_bytes()))
}

fn serialization(error: canonical_json::Error) -> Error {
    Error::new(
        ErrorKind::InvalidQuery,
        format!("query cannot be serialized: {error}"),
        0,
    )
}

/// Only boolean nodes in this condition can change its match exposure.
/// An order inside a nested query is not an order producer in its caller.
fn order_bearing(node: &Value) -> bool {
    crate::depth::deeper(|| {
        let kind = node.get("kind");
        if let Some(kind) = kind.filter(|kind| kind.is_object()) {
            return order_bearing(kind);
        }
        match kind.and_then(Value::as_str) {
            Some("order") => true,
            Some("and" | "or") => node
                .get("conditions")
                .and_then(Value::as_array)
                .is_some_and(|conditions| conditions.iter().any(order_bearing)),
            Some("not") => node.get("condition").is_some_and(order_bearing),
            _ => false,
        }
    })
}

/// A top-level `exists` or `seq` conjunct is one match pattern; their
/// number decides whether `matches` may follow, so repeats are kept.
fn pattern(node: &Value) -> bool {
    let kind = node.get("kind");
    let kind = kind
        .filter(|kind| kind.is_object())
        .and_then(|kind| kind.get("kind"))
        .or(kind);
    matches!(kind.and_then(Value::as_str), Some("exists" | "sequence"))
}

/// Moves `conditions` to `flat`, the conditions of each group of the same
/// `kind` in its place, however deep such groups nest.
fn flatten(conditions: Vec<Value>, kind: &str, flat: &mut Vec<Value>) {
    crate::depth::deeper(|| {
        for mut condition in conditions {
            let nested = condition
                .get_mut("kind")
                .filter(|node| node.get("kind").and_then(Value::as_str) == Some(kind))
                .and_then(|node| node.get_mut("conditions"))
                .and_then(Value::as_array_mut)
                .map(std::mem::take);
            match nested {
                Some(nested) => flatten(nested, kind, flat),
                None => flat.push(condition),
            }
        }
    });
}

/// Flattens the conditions of `fields`, a group of `kind`.
fn flatten_group(fields: &mut serde_json::Map<String, Value>, kind: &str) {
    if let Some(Value::Array(conditions)) = fields.get_mut("conditions") {
        let mut flat = Vec::with_capacity(conditions.len());
        flatten(std::mem::take(conditions), kind, &mut flat);
        *conditions = flat;
    }
}

fn normalize(value: &mut Value) {
    crate::depth::deeper(|| {
        match value {
            Value::Array(values) => {
                for value in values {
                    normalize(value);
                }
            }
            Value::Object(fields) => {
                fields.remove("span");
                if fields.get("implicit") == Some(&Value::Bool(false)) {
                    fields.remove("implicit");
                }
                if matches!(
                    fields.get("kind").and_then(Value::as_str),
                    Some("saved" | "result")
                ) {
                    fields.remove("output");
                }
                if fields.get("kind").and_then(Value::as_str) == Some("scalar") {
                    fields.remove("quoted");
                }
                let unordered = fields
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|kind| matches!(*kind, "and" | "or" | "set"))
                    .map(str::to_owned);
                // Before its parts, so that groups inside each other are
                // sorted once and not again at every level.
                if let Some(kind) = &unordered {
                    flatten_group(fields, kind);
                }
                for value in fields.values_mut() {
                    normalize(value);
                }
                // Set operands below sort by their text, which must not depend on
                // serde_json's preserve_order feature.
                fields.sort_keys();
                if let Some(kind) = unordered {
                    // A part that was reduced to one condition can be a group
                    // of this kind only now.
                    flatten_group(fields, &kind);
                    for key in ["conditions", "values"] {
                        if let Some(Value::Array(values)) = fields.get_mut(key) {
                            // Child serialization is infallible for a JSON value.
                            values.sort_by_cached_key(|value| {
                                serde_json::to_string(&crate::depth::json::Deep(value))
                                    .expect("a JSON value serializes")
                            });
                            let mut kept: Vec<Value> = Vec::with_capacity(values.len());
                            for value in std::mem::take(values) {
                                let repeat = kept.last().is_some_and(|last| {
                                    crate::depth::json::equal(last, &value)
                                        && (kind != "and"
                                            || !(order_bearing(&value) || pattern(&value)))
                                });
                                if repeat {
                                    crate::depth::json::drop(value);
                                } else {
                                    kept.push(value);
                                }
                            }
                            *values = kept;
                        }
                    }
                    // Even a one-term OR changes default binding and match exposure.
                    if kind == "and"
                        && let Some(Value::Array(conditions)) = fields.get("conditions")
                        && conditions.len() == 1
                        && let Some(inner) = conditions[0].get("kind")
                    {
                        let inner = crate::depth::json::clone(inner);
                        crate::depth::json::drop(std::mem::replace(value, inner));
                    }
                }
            }
            _ => {}
        }
    })
}
