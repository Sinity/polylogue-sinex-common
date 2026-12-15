//! A daemon protocol's identity: a hash of what a client and a daemon must
//! agree on to understand each other, with descriptions left out. Two
//! builds speak the same protocol exactly when their identities agree; it
//! is computed from the declarations, so no one keeps it by hand. A daemon
//! compares a request's identity before decoding the rest, since the
//! request of another build may not decode at all, and refuses another.
use crate::{OperationDescription, RequestOption};
use serde_json::{Value, json};
use std::collections::BTreeMap;

impl crate::OperationDeclarations {
    /// The identity of the protocol `operations` (the rows a daemon serves),
    /// the request envelope's schema and the product's `extra` parts (its
    /// native frames or older command table) describe, hashed under
    /// `domain`: 16 hex characters.
    pub fn protocol_identity<'a>(
        &self,
        domain: &str,
        operations: impl IntoIterator<Item = &'a OperationDescription>,
        request: Value,
        extra: Value,
    ) -> String {
        let operations: BTreeMap<_, _> = operations
            .into_iter()
            .map(|description| {
                let operation = json!({
                    "arguments": schema_shape(description.input_schema.clone()),
                    "reply": schema_shape(description.output_schema.clone()),
                    "event": description.event_schema.clone().map(schema_shape),
                });
                (description.spec.name.as_str(), operation)
            })
            .collect();
        let options: Vec<&str> = RequestOption::ALL
            .into_iter()
            .filter(|option| self.accepts(*option))
            .map(RequestOption::name)
            .collect();
        let protocol = json!({
            "request": schema_shape(request),
            "operations": operations,
            "options": options,
            "extra": extra,
        });
        canonical_json::canonical_hash(domain, &protocol)
            .expect("the protocol schemas have a canonical representation")
            .to_hex()[..16]
            .to_owned()
    }
}

/// A JSON Schema without its annotations (descriptions, titles, examples
/// and comments), which do not change what a peer reads.
pub fn schema_shape(mut schema: Value) -> Value {
    remove_annotations(&mut schema);
    schema
}

fn remove_annotations(schema: &mut Value) {
    let Some(schema) = schema.as_object_mut() else {
        return;
    };
    for annotation in ["description", "title", "examples", "$comment"] {
        schema.remove(annotation);
    }
    for (keyword, value) in schema {
        match keyword.as_str() {
            "$defs" | "definitions" | "properties" | "patternProperties" | "dependentSchemas"
            | "dependencies" => {
                if let Some(members) = value.as_object_mut() {
                    for schema in members.values_mut() {
                        remove_annotations(schema);
                    }
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" | "items" if value.is_array() => {
                for schema in value.as_array_mut().expect("a schema array") {
                    remove_annotations(schema);
                }
            }
            "items"
            | "additionalItems"
            | "contains"
            | "unevaluatedItems"
            | "propertyNames"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "not"
            | "if"
            | "then"
            | "else"
            | "contentSchema" => remove_annotations(value),
            _ => {}
        }
    }
}
