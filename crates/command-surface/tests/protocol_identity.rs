//! The protocol identity changes exactly when what a peer reads changes.
use command_surface::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A synthetic row's arguments.
#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Arguments {
    /// What to look for
    text: String,
}

/// The same arguments, described differently.
#[derive(Deserialize, JsonSchema)]
#[schemars(rename = "Arguments")]
#[allow(dead_code)]
struct Redescribed {
    /// Words to match, in any order
    text: String,
}

/// The arguments with another field.
#[derive(Deserialize, JsonSchema)]
#[schemars(rename = "Arguments")]
#[allow(dead_code)]
struct Widened {
    text: String,
    limit: Option<u32>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Reply {
    rows: Vec<String>,
}

fn identity<A: JsonSchema>(options: &[RequestOption], extra: Value) -> String {
    let mut builder = OperationDeclarations::builder("example", Deadlines::default());
    builder
        .declare_tool(ToolFamily {
            name: "read".into(),
            access: Access::Read,
            description: "Reads".into(),
            open_world: false,
            idempotent: true,
            destructive: false,
        })
        .unwrap();
    builder
        .declare::<A, Reply>(
            OperationSpec::request("find", &["find"], "read", "Find", "Rows"),
            |reply, _| format!("{}\n", reply.rows.join(",")),
        )
        .unwrap();
    for option in options {
        builder.accept(*option);
    }
    let declarations = builder.finish();
    declarations.protocol_identity(
        "example-socket",
        declarations.descriptions(),
        json!({"type": "object"}),
        extra,
    )
}

#[test]
fn descriptions_do_not_change_the_identity_and_shapes_do() {
    let base = identity::<Arguments>(&[], json!(null));
    assert_eq!(base.len(), 16);
    assert!(base.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(identity::<Redescribed>(&[], json!(null)), base);
    assert_ne!(identity::<Widened>(&[], json!(null)), base);
    assert_ne!(
        identity::<Arguments>(&[RequestOption::Cursor], json!(null)),
        base
    );
    assert_ne!(
        identity::<Arguments>(&[], json!({"frames": ["record"]})),
        base
    );
}

#[test]
fn the_shape_follows_the_schema_not_its_descriptions() {
    let hash = |schema: Value| canonical_json::canonical_json(&schema_shape(schema)).unwrap();
    let reply = serde_json::json!({
        "type": "object",
        "properties": {"count": {"type": "integer", "description": "How many"}},
        "required": ["count"],
    });
    let described = serde_json::json!({
        "type": "object",
        "title": "Reply",
        "properties": {"count": {"type": "integer", "description": "The count", "examples": [3]}},
        "required": ["count"],
    });
    let renamed = serde_json::json!({
        "type": "object",
        "properties": {"total": {"type": "integer", "description": "How many"}},
        "required": ["total"],
    });
    let added = serde_json::json!({
        "type": "object",
        "properties": {"count": {"type": "integer"}, "more": {"type": "boolean"}},
        "required": ["count"],
    });
    assert_eq!(hash(reply.clone()), hash(described));
    assert_ne!(hash(reply.clone()), hash(renamed));
    assert_ne!(hash(reply), hash(added));
}

#[test]
fn property_and_definition_names_are_part_of_the_schema_shape() {
    // All three names are also annotation keywords in a schema object.
    let schema = json!({
        "properties": {
            "title": {"$ref": "#/$defs/description", "description": "A title"},
            "examples": {"type": "array"},
        },
        "$defs": {
            "description": {"type": "string", "title": "Description"},
        },
    });
    let mut changed = schema.clone();
    changed["$defs"]["description"]["type"] = "integer".into();
    assert_ne!(schema_shape(schema.clone()), schema_shape(changed));
    let mut changed = schema.clone();
    changed["properties"]["title"] = json!({"type": "integer"});
    assert_ne!(schema_shape(schema.clone()), schema_shape(changed));
    let mut edited = schema.clone();
    edited["properties"]["title"]["description"] = "Help for the title".into();
    edited["$defs"]["description"]["title"] = "Edited help".into();
    assert_eq!(schema_shape(schema), schema_shape(edited));
}

#[test]
fn literal_defaults_and_branch_shapes_are_part_of_the_schema_shape() {
    let schema = json!({
        "oneOf": [
            {"properties": {"direction": {"default": {"title": "input"}}}},
            {"properties": {"direction": {"enum": [{"examples": ["output"]}]}}},
        ],
        "items": {"const": {"description": "request"}},
    });
    for (pointer, replacement) in [
        (
            "/oneOf/0/properties/direction/default/title",
            json!("answer"),
        ),
        (
            "/oneOf/1/properties/direction/enum/0/examples/0",
            json!("reply"),
        ),
        ("/items/const/description", json!("changed")),
    ] {
        let mut changed = schema.clone();
        *changed.pointer_mut(pointer).unwrap() = replacement;
        assert_ne!(
            schema_shape(schema.clone()),
            schema_shape(changed),
            "{pointer}"
        );
    }
}
