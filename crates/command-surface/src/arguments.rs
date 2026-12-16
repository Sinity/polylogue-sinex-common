//! The command line of one row: checking its argument declarations against
//! its request type, reading a command line into a request, writing a
//! request back as a command line, and its usage line.
use crate::operation::{Forms, GLOBAL_FLAGS, valid_word};
use crate::{
    ArgumentForm, ArgumentSpec, Deadline, Failure, Format, OperationDeclarations,
    OperationDescription, OperationKind, RequestOption, RunnableRequest, bad_request,
    quote_argument,
};
use serde_json::{Map, Value};
use std::{borrow::Cow, fmt::Write as _};

/// How a request field's value is written as words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueKind {
    /// Taken as written.
    Text,
    Boolean,
    /// Each word one item.
    List(Box<ValueKind>),
    /// Written as JSON (numbers, objects, enums of objects).
    Json,
}

/// The shared CLI projection used by help, completion adapters and parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliArgument {
    pub spec: ArgumentSpec,
    pub kind: ValueKind,
    pub required: bool,
    /// Closed choices for the textual word this argument accepts.
    pub choices: Vec<String>,
}

pub(crate) fn resolve<'a>(schema: &'a Value, root: &'a Value) -> &'a Value {
    match schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
    {
        Some(name) => root["$defs"].get(name).unwrap_or(schema),
        None => schema,
    }
}

/// Whether a typed field permits a JSON type, including nullable choices.
pub(crate) fn schema_has_type(schema: &Value, root: &Value, kind: &str) -> bool {
    let schema = resolve(schema, root);
    schema["type"] == kind
        || schema["type"]
            .as_array()
            .is_some_and(|types| types.iter().any(|value| value == kind))
        || ["anyOf", "oneOf"].iter().any(|key| {
            schema[*key].as_array().is_some_and(|choices| {
                choices
                    .iter()
                    .any(|choice| schema_has_type(choice, root, kind))
            })
        })
}

fn value_kind(schema: &Value, root: &Value) -> ValueKind {
    let schema = resolve(schema, root);
    for key in ["anyOf", "oneOf"] {
        if let Some(choices) = schema.get(key).and_then(Value::as_array) {
            let choices: Vec<&Value> = choices
                .iter()
                .filter(|choice| resolve(choice, root).get("type") != Some(&Value::from("null")))
                .collect();
            return match choices.as_slice() {
                [only] => value_kind(only, root),
                _ if choices
                    .iter()
                    .all(|choice| value_kind(choice, root) == ValueKind::Text) =>
                {
                    ValueKind::Text
                }
                _ => ValueKind::Json,
            };
        }
    }
    let types: Vec<&str> = match &schema["type"] {
        Value::String(name) => vec![name.as_str()],
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| *name != "null")
            .collect(),
        _ => vec![],
    };
    match types.as_slice() {
        ["string"] => ValueKind::Text,
        ["boolean"] => ValueKind::Boolean,
        ["array"] => ValueKind::List(Box::new(value_kind(&schema["items"], root))),
        [] if schema.get("const").is_some_and(Value::is_string)
            || schema
                .get("enum")
                .and_then(Value::as_array)
                .is_some_and(|values| values.iter().all(Value::is_string)) =>
        {
            ValueKind::Text
        }
        _ => ValueKind::Json,
    }
}

fn property<'a>(description: &'a OperationDescription, name: &str) -> Option<&'a Value> {
    argument_properties(description)?.get(name)
}

fn argument_properties(description: &OperationDescription) -> Option<&Map<String, Value>> {
    if description.cli_stdin {
        return None;
    }
    description.input_schema["properties"].as_object()
}
/// Field metadata takes precedence over a directly referenced type.
fn null_spelling<'a>(description: &'a OperationDescription, name: &str) -> Option<&'a Value> {
    let field = property(description, name)?;
    field
        .get("cli_null")
        .or_else(|| resolve(field, &description.input_schema).get("cli_null"))
}
/// A nullable JSON value can declare its human command-line spelling.
fn null_word<'a>(description: &'a OperationDescription, name: &str) -> Option<&'a str> {
    null_spelling(description, name)?.as_str()
}
fn declared_word(
    description: &OperationDescription,
    name: &str,
    kind: &ValueKind,
    word: &str,
    flag: &str,
) -> Result<Value, Failure> {
    if null_word(description, name) == Some(word) {
        Ok(Value::Null)
    } else {
        word_value(kind, word, flag)
    }
}
fn kind_of(description: &OperationDescription, name: &str) -> ValueKind {
    property(description, name).map_or(ValueKind::Json, |schema| {
        value_kind(schema, &description.input_schema)
    })
}
pub(crate) fn required(description: &OperationDescription, name: &str) -> bool {
    description.input_schema["required"]
        .as_array()
        .is_some_and(|names| names.iter().any(|n| n == name))
}
fn argument_kind(description: &OperationDescription, argument: &ArgumentSpec) -> ValueKind {
    if !argument.calling_process {
        return kind_of(description, &argument.name);
    }
    match argument.form {
        ArgumentForm::Flag => ValueKind::Boolean,
        ArgumentForm::Repeated => ValueKind::List(Box::new(ValueKind::Text)),
        _ => ValueKind::Text,
    }
}
fn text_choices(schema: &Value, root: &Value) -> Option<Vec<String>> {
    let schema = resolve(schema, root);
    if let Some(value) = schema.get("const").and_then(Value::as_str) {
        return Some(vec![value.to_owned()]);
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .filter(|value| !value.is_null())
            .map(|value| value.as_str().map(str::to_owned))
            .collect();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            let mut choices = vec![];
            for branch in branches
                .iter()
                .filter(|branch| resolve(branch, root).get("type") != Some(&Value::from("null")))
            {
                for choice in text_choices(branch, root)? {
                    if !choices.contains(&choice) {
                        choices.push(choice);
                    }
                }
            }
            return Some(choices);
        }
    }
    None
}
fn argument_choices(
    description: &OperationDescription,
    argument: &ArgumentSpec,
    kind: &ValueKind,
) -> Vec<String> {
    let Some(schema) = property(description, &argument.name).filter(|_| !argument.calling_process)
    else {
        return vec![];
    };
    let schema = resolve(schema, &description.input_schema);
    let choice = match kind {
        ValueKind::Text => Some(schema),
        ValueKind::List(item)
            if **item == ValueKind::Text && argument.form == ArgumentForm::Repeated =>
        {
            schema.get("items")
        }
        _ => None,
    };
    choice
        .and_then(|schema| text_choices(schema, &description.input_schema))
        .unwrap_or_default()
}
fn project_argument(description: &OperationDescription, spec: ArgumentSpec) -> CliArgument {
    let kind = argument_kind(description, &spec);
    CliArgument {
        choices: argument_choices(description, &spec, &kind),
        kind,
        required: !spec.calling_process && required(description, &spec.name),
        spec,
    }
}

pub(crate) fn projection(
    description: &OperationDescription,
    globals: &[ArgumentSpec],
) -> Vec<CliArgument> {
    let mut arguments: Vec<_> = description
        .spec
        .arguments
        .iter()
        .cloned()
        .map(|spec| project_argument(description, spec))
        .collect();
    if let Some(properties) = argument_properties(description) {
        for (name, schema) in properties {
            if description.spec.argument(name).is_some() {
                continue;
            }
            let spec = ArgumentSpec::new(
                name,
                ArgumentForm::Named,
                schema["description"].as_str().unwrap_or(""),
            );
            arguments.push(project_argument(description, spec));
        }
    }
    arguments.extend(
        globals
            .iter()
            .filter(|argument| !(description.cli_stdin && argument.name == "request"))
            .cloned()
            .map(|spec| project_argument(description, spec)),
    );
    arguments
}

pub(crate) fn check_globals(
    description: &OperationDescription,
    globals: &[ArgumentSpec],
) -> Result<(), Failure> {
    for global in globals {
        if description
            .spec
            .arguments
            .iter()
            .any(|argument| argument.flag() == global.flag())
            || argument_properties(description).is_some_and(|properties| {
                properties
                    .keys()
                    .any(|name| name.replace('_', "-") == global.name.replace('_', "-"))
            })
        {
            return Err(bad_request(format!(
                "{}: {} collides with a CLI global",
                description.spec.name, global.name
            )));
        }
    }
    Ok(())
}

fn is_positional(form: ArgumentForm) -> bool {
    matches!(
        form,
        ArgumentForm::Positional | ArgumentForm::Words | ArgumentForm::Rest
    )
}

/// Reject argument declarations the request type cannot hold or the command
/// line cannot read back unambiguously.
pub(crate) fn check_arguments(
    description: &OperationDescription,
    request_options: bool,
) -> Result<(), Failure> {
    let spec = &description.spec;
    let refuse = |message: String| Err(bad_request(format!("{}: {message}", spec.name)));
    // A field is written `--name` unless it is declared positional, so no
    // field written as a flag may take a flag every row already has.
    let positional = |name: &str| {
        spec.argument(name)
            .is_some_and(|argument| is_positional(argument.form))
    };
    if request_options
        && let Some(properties) = argument_properties(description)
        && let Some(name) = properties.keys().find(|name| {
            !positional(name) && GLOBAL_FLAGS.contains(&name.replace('_', "-").as_str())
        })
    {
        return refuse(format!(
            "request field {name} would be written as --{}, a flag of every row",
            name.replace('_', "-")
        ));
    }
    if let Some(properties) = argument_properties(description) {
        for (name, schema) in properties {
            if let Some(spelling) = null_spelling(description, name) {
                let valid = spelling.as_str().is_some_and(|word| {
                    valid_word(word, '-')
                        && !matches!(serde_json::from_str::<Value>(word), Ok(value) if !value.is_null())
                }) && schema_has_type(schema, &description.input_schema, "null")
                    && kind_of(description, name) == ValueKind::Json
                    && spec.argument(name).is_none_or(|argument| {
                        matches!(
                            argument.form,
                            ArgumentForm::Named | ArgumentForm::Positional
                        )
                    });
                if !valid {
                    return refuse(format!(
                        "{name}: cli_null needs a plain word on a nullable JSON argument"
                    ));
                }
            }
        }
    }
    let mut seen_optional_positional = false;
    let mut seen_words = false;
    for (index, argument) in spec.arguments.iter().enumerate() {
        if !valid_word(&argument.name, '_') {
            return refuse(format!("argument name {:?} is not plain", argument.name));
        }
        if spec.arguments[..index]
            .iter()
            .any(|other| other.name == argument.name)
        {
            return refuse(format!("argument {} is declared twice", argument.name));
        }
        if request_options
            && !is_positional(argument.form)
            && GLOBAL_FLAGS.contains(&argument.flag().trim_start_matches('-'))
        {
            return refuse(format!("{} is a flag of every row", argument.flag()));
        }
        if let Some(short) = argument.short
            && (!short.is_ascii_alphabetic()
                || spec.arguments[..index]
                    .iter()
                    .any(|other| other.short == Some(short)))
        {
            return refuse(format!("short flag -{short} is not a free letter"));
        }
        let exists = property(description, &argument.name).is_some();
        if argument.value_delimiter.is_some()
            && (argument.form != ArgumentForm::Repeated
                || !matches!(argument_kind(description, argument), ValueKind::List(_)))
        {
            return refuse(format!(
                "{} declares a delimiter without a repeated list",
                argument.name
            ));
        }
        if argument.calling_process {
            if exists || is_positional(argument.form) {
                return refuse(format!(
                    "{} acts on the calling process, so it is a named flag outside the request",
                    argument.name
                ));
            }
            continue;
        }
        if !exists {
            return refuse(format!("{} is not a field of the request", argument.name));
        }
        let kind = kind_of(description, &argument.name);
        let fits = match argument.form {
            ArgumentForm::Flag => kind == ValueKind::Boolean,
            ArgumentForm::Repeated => matches!(kind, ValueKind::List(_)),
            ArgumentForm::Words | ArgumentForm::Rest => {
                matches!(kind, ValueKind::Text | ValueKind::List(_))
            }
            ArgumentForm::Positional | ArgumentForm::Named => true,
        };
        if !fits {
            return refuse(format!(
                "{} cannot be written as {:?} given its type",
                argument.name, argument.form
            ));
        }
        if is_positional(argument.form) {
            if seen_words {
                return refuse(format!(
                    "{} follows a positional that takes the remaining words",
                    argument.name
                ));
            }
            if seen_optional_positional && required(description, &argument.name) {
                return refuse(format!(
                    "required {} follows an optional positional",
                    argument.name
                ));
            }
            seen_optional_positional |= !required(description, &argument.name);
            seen_words |= matches!(argument.form, ArgumentForm::Words | ArgumentForm::Rest);
        }
    }
    Ok(())
}

/// A command line read against the table: the request (`--json` is its
/// format), how the row runs, and the flags that act on the calling process.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCommand {
    pub request: RunnableRequest,
    pub kind: OperationKind,
    /// `--json`: print the answer as JSON. The request asks for JSON rows
    /// too when the table serves the `format` option.
    pub json: bool,
    pub calling_process: Map<String, Value>,
}

fn word_value(kind: &ValueKind, word: &str, flag: &str) -> Result<Value, Failure> {
    match kind {
        ValueKind::Text => Ok(Value::String(word.to_owned())),
        ValueKind::Boolean => match word {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(bad_request(format!("{flag} is true or false"))),
        },
        ValueKind::List(item) => word_value(item, word, flag),
        ValueKind::Json => {
            serde_json::from_str(word).map_err(|e| bad_request(format!("{flag}: {e}")))
        }
    }
}

/// A boolean query value: present without a value, `true`/`1` or
/// `false`/`0`. Anything else is refused rather than read as false.
fn query_boolean(key: &str, text: &str) -> Result<Value, Failure> {
    match text {
        "" | "true" | "1" => Ok(Value::Bool(true)),
        "false" | "0" => Ok(Value::Bool(false)),
        _ => Err(bad_request(format!("{key} is true, false, 1 or 0"))),
    }
}

/// `request`'s arguments as the flat pairs [`http_argument`] reads back, or
/// `None` when one of them cannot be written so.
/// The value with every object's members in key order, whether or not the
/// build's serde_json keeps insertion order, so a printed form is canonical.
fn sorted_keys(value: &Value) -> Value {
    match value {
        Value::Object(members) => {
            let mut sorted: Vec<_> = members.iter().collect();
            sorted.sort_by(|(left, _), (right, _)| left.as_bytes().cmp(right.as_bytes()));
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, value)| (key.clone(), sorted_keys(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}

fn flat_arguments(
    description: &OperationDescription,
    request: &RunnableRequest,
) -> Option<Vec<(String, String)>> {
    let arguments = request.arguments.as_object()?;
    // A `format` field takes the flat `format` pair from the envelope option.
    if request.format != Format::Text && property(description, "format").is_some() {
        return None;
    }
    let mut pairs = Vec::new();
    for (name, value) in arguments {
        let reserved = matches!(
            name.as_str(),
            "operation"
                | "arguments"
                | "request_id"
                | "cursor"
                | "deadline"
                | "budget_tokens"
                | "fresh"
        );
        if reserved {
            return None;
        }
        let field = property(description, name)?;
        let kind = value_kind(field, &description.input_schema);
        if value.is_null() {
            match (null_word(description, name), &kind) {
                (None, _) => continue,
                (Some(_), ValueKind::Text | ValueKind::List(_)) => return None,
                (Some(word), _) => {
                    pairs.push((name.clone(), word.to_owned()));
                    continue;
                }
            }
        }
        match (&kind, value) {
            (ValueKind::List(item), Value::Array(items)) if **item == ValueKind::Text => {
                if items.is_empty() {
                    return None;
                }
                for item in items {
                    pairs.push((name.clone(), item.as_str()?.to_owned()));
                }
            }
            (ValueKind::Text, Value::String(text)) => pairs.push((name.clone(), text.clone())),
            (ValueKind::Text, _) => return None,
            (ValueKind::Boolean, Value::Bool(flag)) => pairs.push((name.clone(), flag.to_string())),
            (ValueKind::Boolean, _) => return None,
            (_, value) => {
                let text = value.to_string();
                if null_word(description, name) == Some(text.as_str()) {
                    return None;
                }
                pairs.push((name.clone(), text));
            }
        }
    }
    Some(pairs)
}

/// Decode one field from flat HTTP query pairs. Only the enclosing
/// operation knows which pairs are envelope options. Step fields such
/// as cursor and format are ordinary fields of the selected verb.
pub(crate) fn http_argument(
    description: &OperationDescription,
    arguments: &mut Map<String, Value>,
    key: &str,
    text: &str,
) -> Result<(), Failure> {
    let field = property(description, key)
        .ok_or_else(|| bad_request(format!("unknown query field {key}")))?;
    let kind = value_kind(field, &description.input_schema);
    if matches!(&kind, ValueKind::List(item) if **item == ValueKind::Text) {
        arguments
            .entry(key)
            .or_insert_with(|| Value::Array(vec![]))
            .as_array_mut()
            .expect("HTTP repeated values form a list")
            .push(Value::String(text.into()));
        return Ok(());
    }
    if arguments.contains_key(key) {
        return Err(bad_request(format!("duplicate {key}")));
    }
    let value = match kind {
        ValueKind::Text => Value::String(text.into()),
        ValueKind::Boolean => query_boolean(key, text)?,
        _ => declared_word(description, key, &ValueKind::Json, text, key)?,
    };
    arguments.insert(key.into(), value);
    Ok(())
}

impl OperationDeclarations {
    /// The row a command line names: the longest matching command, else the
    /// default operation with every word its own.
    fn command_row(&self, args: &[String]) -> Option<(&OperationDescription, usize)> {
        self.descriptions()
            .iter()
            .filter(|d| !d.spec.command.is_empty() && args.starts_with(&d.spec.command))
            .max_by_key(|d| d.spec.command.len())
            .map(|d| (d, d.spec.command.len()))
            .or_else(|| self.default_operation().map(|d| (d, 0)))
    }

    pub fn cli_arguments(&self, operation: &str) -> Result<Vec<CliArgument>, Failure> {
        let description = self
            .descriptions()
            .iter()
            .find(|d| d.spec.name == operation)
            .ok_or_else(|| bad_request("unknown operation"))?;
        if description.spec.command.is_empty() {
            return Err(bad_request(format!(
                "{operation} has no command-line surface"
            )));
        }
        Ok(projection(description, self.cli_globals()))
    }
    /// Decode already URL-decoded query pairs through the same typed field
    /// projection as the CLI. Envelope identity and argument JSON stay distinct.
    pub fn parse_http_query(
        &self,
        operation: &str,
        pairs: &[(String, String)],
        request_id: impl Into<String>,
    ) -> Result<RunnableRequest, Failure> {
        let description = self
            .descriptions()
            .iter()
            .find(|description| description.spec.name == operation)
            .ok_or_else(|| bad_request("unknown operation"))?;
        if description.spec.http_route.is_none() {
            return Err(bad_request(format!("{operation} has no HTTP surface")));
        }
        let canonical = pairs
            .iter()
            .any(|(key, _)| matches!(key.as_str(), "operation" | "arguments"));
        let mut envelope = Map::new();
        envelope.insert("operation".into(), Value::String(operation.to_owned()));
        envelope.insert("request_id".into(), Value::String(request_id.into()));
        let mut seen = std::collections::BTreeSet::new();
        let mut arguments = Map::new();
        for (key, text) in pairs {
            let reserved = matches!(
                key.as_str(),
                "request_id" | "cursor" | "deadline" | "budget_tokens" | "fresh"
            );
            if !canonical && !reserved && (key != "format" || property(description, key).is_some())
            {
                http_argument(description, &mut arguments, key, text)?;
                continue;
            }
            if !seen.insert(key.clone()) {
                return Err(bad_request(format!("duplicate {key}")));
            }
            let value = match key.as_str() {
                "operation" | "request_id" | "cursor" | "format" => Value::String(text.clone()),
                "arguments" if canonical => serde_json::from_str(text)
                    .map_err(|error| bad_request(format!("{key} needs JSON: {error}")))?,
                "deadline" | "budget_tokens" => {
                    if !canonical && text == "none" {
                        Value::Null
                    } else {
                        serde_json::from_str(text)
                            .map_err(|error| bad_request(format!("{key} needs JSON: {error}")))?
                    }
                }
                "fresh" if canonical => serde_json::from_str(text)
                    .map_err(|error| bad_request(format!("{key} needs a JSON boolean: {error}")))?,
                "fresh" => query_boolean(key, text)?,
                _ => return Err(bad_request(format!("unknown query field {key}"))),
            };
            envelope.insert(key.clone(), value);
        }
        if !canonical {
            envelope.insert("arguments".into(), Value::Object(arguments));
        }
        let request: RunnableRequest = serde_json::from_value(Value::Object(envelope))
            .map_err(|error| bad_request(error.to_string()))?;
        if request.operation != operation {
            return Err(bad_request("route does not match operation"));
        }
        self.validate_steps(&request.operation, &request.arguments)?;
        Ok(request)
    }
    /// The query pairs (not yet URL-encoded) that [`Self::parse_http_query`]
    /// reads back as `request`, except its `request_id`: a link is a new
    /// request, and the serving daemon assigns its identity. Arguments are
    /// flat fields, a text list repeating its field, when each one can be
    /// written that way; otherwise the request takes the canonical form,
    /// `operation` and `arguments` as JSON beside the envelope options.
    pub fn http_query(&self, request: &RunnableRequest) -> Result<Vec<(String, String)>, Failure> {
        let description = self
            .descriptions()
            .iter()
            .find(|description| description.spec.name == request.operation)
            .ok_or_else(|| bad_request("unknown operation"))?;
        if description.spec.http_route.is_none() {
            return Err(bad_request(format!(
                "{} has no HTTP surface",
                request.operation
            )));
        }
        let flat = flat_arguments(description, request);
        let canonical = flat.is_none();
        let mut pairs = flat.unwrap_or_else(|| {
            vec![
                ("operation".into(), request.operation.clone()),
                (
                    "arguments".into(),
                    sorted_keys(&request.arguments).to_string(),
                ),
            ]
        });
        if let Some(cursor) = &request.cursor {
            pairs.push(("cursor".into(), cursor.clone()));
        }
        let number_or_none = |value: Value| match value {
            Value::Null if !canonical => "none".to_owned(),
            value => value.to_string(),
        };
        if request.deadline != Deadline::Default {
            pairs.push((
                "deadline".into(),
                number_or_none(serde_json::to_value(request.deadline).expect("deadline")),
            ));
        }
        if !request.budget_tokens.is_default() {
            pairs.push((
                "budget_tokens".into(),
                number_or_none(serde_json::to_value(request.budget_tokens).expect("budget")),
            ));
        }
        if request.fresh {
            pairs.push(("fresh".into(), "true".into()));
        }
        if request.format == Format::Json {
            pairs.push(("format".into(), "json".into()));
        }
        Ok(pairs)
    }
    // Move recognized globals around command words behind the matched command.
    // Stop as soon as all command words match: Rest and `--` belong to the
    // row parser, which is the only owner of the remaining lexical input.
    fn ordered_cli_words<'a>(&self, args: &'a [String]) -> Result<Cow<'a, [String]>, Failure> {
        let skip_globals = |mut index: usize| -> Result<usize, Failure> {
            while let Some(flag) = args.get(index).and_then(|word| word.strip_prefix("--")) {
                let (name, inline) = flag
                    .split_once('=')
                    .map_or((flag, false), |(name, _)| (name, true));
                if !GLOBAL_FLAGS.contains(&name)
                    && !self
                        .cli_globals()
                        .iter()
                        .any(|argument| argument.flag().trim_start_matches('-') == name)
                {
                    break;
                }
                index += 1;
                if !inline && !matches!(name, "json" | "fresh") {
                    if args.get(index).is_none() {
                        return Err(bad_request(format!("--{name} needs a value")));
                    }
                    index += 1;
                }
            }
            Ok(index)
        };
        let prefix = skip_globals(0)?;
        let mut selected: Option<(&OperationDescription, usize, Vec<String>)> = None;
        for description in self
            .descriptions()
            .iter()
            .filter(|d| !d.spec.command.is_empty())
        {
            let mut index = prefix;
            let mut globals = args[..prefix].to_vec();
            let mut matches = true;
            for (position, word) in description.spec.command.iter().enumerate() {
                if position > 0 {
                    let end = skip_globals(index)?;
                    globals.extend_from_slice(&args[index..end]);
                    index = end;
                }
                if args.get(index) != Some(word) {
                    matches = false;
                    break;
                }
                index += 1;
            }
            if matches
                && selected.as_ref().is_none_or(|(command, _, _)| {
                    command.spec.command.len() < description.spec.command.len()
                })
            {
                selected = Some((description, index, globals));
            }
        }
        let Some((description, end, globals)) = selected else {
            return Ok(Cow::Borrowed(args));
        };
        if globals.is_empty() {
            return Ok(Cow::Borrowed(args));
        }
        let mut ordered = description.spec.command.clone();
        ordered.extend(globals);
        ordered.extend_from_slice(&args[end..]);
        Ok(Cow::Owned(ordered))
    }

    /// Read a command line into its row's request. Fields come from the
    /// row's argument declarations and request schema; `--request JSON`
    /// supplies the whole value for any type. `--json`, `--deadline MS|none`,
    /// `--request-id ID`, `--budget N`, `--cursor C` and `--fresh` work on
    /// every row.
    pub fn parse_cli(
        &self,
        args: &[String],
        request_id: impl Into<String>,
    ) -> Result<ParsedCommand, Failure> {
        let ordered = self.ordered_cli_words(args)?;
        let args = ordered.as_ref();
        let (description, start) = self
            .command_row(args)
            .ok_or_else(|| bad_request("unknown command; use --help"))?;
        let parsed = parse_arguments(
            description,
            args,
            request_id,
            ArgumentScope::Command(self, start),
        )?;
        self.validate_steps(&parsed.request.operation, &parsed.request.arguments)?;
        Ok(parsed)
    }
}

/// A command accepts request options; a step accepts its declared fields.
pub(crate) enum ArgumentScope<'a> {
    Command(&'a OperationDeclarations, usize),
    Step,
}

pub(crate) fn parse_arguments(
    description: &OperationDescription,
    args: &[String],
    request_id: impl Into<String>,
    scope: ArgumentScope<'_>,
) -> Result<ParsedCommand, Failure> {
    let (command, start, globals) = match scope {
        ArgumentScope::Command(command, start) => (Some(command), start, command.cli_globals()),
        ArgumentScope::Step => (None, 0, &[][..]),
    };
    let spec = &description.spec;
    let mut fields = Map::new();
    let mut calling_process = Map::new();
    let mut request = None;
    let mut deadline = Deadline::Default;
    let mut budget_tokens = crate::TokenBudget::Default;
    let mut cursor = None;
    let mut fresh = false;
    let mut id = request_id.into();
    let mut json = false;
    let positionals: Vec<&ArgumentSpec> = spec
        .arguments
        .iter()
        .filter(|a| is_positional(a.form))
        .collect();
    let mut positional = 0;
    let mut words: Vec<String> = vec![];
    let mut options_done = false;
    let mut rest = false;
    let mut index = start;
    let mut first_operand = true;
    let argument_named = |flag: &str| -> Option<ArgumentSpec> {
        if let Some(argument) = spec
            .arguments
            .iter()
            .chain(globals)
            .find(|a| a.flag() == flag)
        {
            return (command.is_some() || !is_positional(argument.form)).then(|| argument.clone());
        }
        let name = flag.trim_start_matches("--");
        let name = if property(description, name).is_some() {
            name.to_owned()
        } else {
            name.replace('-', "_")
        };
        if command.is_none()
            && spec
                .argument(&name)
                .is_some_and(|argument| is_positional(argument.form))
        {
            return None;
        }
        property(description, &name).map(|_| ArgumentSpec::new(name, ArgumentForm::Named, ""))
    };
    while index < args.len() {
        let word = &args[index];
        index += 1;
        if rest {
            words.push(word.clone());
            continue;
        }
        if !options_done && word == "--" {
            options_done = true;
            continue;
        }
        let flag = if options_done {
            None
        } else if word.starts_with("--") {
            Some(word.clone())
        } else {
            word.strip_prefix('-')
                .and_then(|short| {
                    let mut chars = short.chars();
                    match (chars.next(), chars.next()) {
                        (Some(letter), None) if letter.is_ascii_alphabetic() => Some(letter),
                        _ => None,
                    }
                })
                .and_then(|letter| spec.arguments.iter().find(|a| a.short == Some(letter)))
                .map(ArgumentSpec::flag)
        };
        let Some(flag) = flag else {
            if start == 0
                && first_operand
                && command.is_some_and(|command| !command.accepts_default_first(word))
            {
                return Err(bad_request(format!(
                    "unknown command {word:?}; use {} {} ...",
                    command
                        .expect("a command checks its first operand")
                        .product(),
                    spec.command.join(" ")
                )));
            }
            first_operand = false;
            let argument = positionals
                .get(positional)
                .ok_or_else(|| bad_request(format!("unexpected word {word}")))?;
            match argument.form {
                ArgumentForm::Positional => {
                    let kind = match kind_of(description, &argument.name) {
                        ValueKind::List(_) => ValueKind::Json,
                        kind => kind,
                    };
                    let value =
                        declared_word(description, &argument.name, &kind, word, &argument.name)?;
                    fields.insert(argument.name.clone(), value);
                    positional += 1;
                }
                ArgumentForm::Rest => {
                    words.push(word.clone());
                    rest = true;
                }
                _ => words.push(word.clone()),
            }
            continue;
        };
        let (flag, inline) = match flag.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (flag, None),
        };
        let mut value = || -> Result<String, Failure> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            let value = args
                .get(index)
                .cloned()
                .ok_or_else(|| bad_request(format!("{flag} needs a value")))?;
            index += 1;
            Ok(value)
        };
        match flag.as_str() {
            "--json" if command.is_some() && inline.is_none() => json = true,
            "--deadline" if command.is_some() => deadline = value()?.parse()?,
            "--request-id" if command.is_some() => id = value()?,
            "--cursor" if command.is_some() => cursor = Some(value()?),
            "--fresh" if command.is_some() && inline.is_none() => fresh = true,
            "--budget" if command.is_some() => budget_tokens = value()?.parse()?,
            "--request" if command.is_some() => {
                if description.cli_stdin {
                    return Err(bad_request(format!(
                        "{} reads its argument object from standard input",
                        spec.name
                    )));
                }
                if request.is_some() {
                    return Err(bad_request("duplicate --request"));
                }
                request = Some(
                    serde_json::from_str::<Value>(&value()?)
                        .map_err(|e| bad_request(e.to_string()))?,
                );
            }
            _ => {
                let argument = argument_named(&flag)
                    .ok_or_else(|| bad_request(format!("unknown argument {flag}")))?;
                let target = if argument.calling_process {
                    &mut calling_process
                } else {
                    &mut fields
                };
                let kind = argument_kind(description, &argument);
                match argument.form {
                    ArgumentForm::Flag => {
                        let value = match &inline {
                            None => Value::Bool(true),
                            Some(word) => word_value(&ValueKind::Boolean, word, &flag)?,
                        };
                        if target.insert(argument.name.clone(), value).is_some() {
                            return Err(bad_request(format!("duplicate {flag}")));
                        }
                    }
                    ArgumentForm::Repeated => {
                        let word = value()?;
                        let words: Vec<&str> = match argument.value_delimiter {
                            Some(delimiter) => word.split(delimiter).collect(),
                            None => vec![word.as_str()],
                        };
                        let items = words
                            .into_iter()
                            .map(|word| word_value(&kind, word, &flag))
                            .collect::<Result<Vec<_>, _>>()?;
                        target
                            .entry(argument.name.clone())
                            .or_insert_with(|| Value::Array(vec![]))
                            .as_array_mut()
                            .expect("repeated values are a list")
                            .extend(items);
                    }
                    _ => {
                        // A list written with one flag is written whole, as JSON.
                        let kind = match kind {
                            ValueKind::List(_) => ValueKind::Json,
                            kind => kind,
                        };
                        let item =
                            declared_word(description, &argument.name, &kind, &value()?, &flag)?;
                        if target.insert(argument.name.clone(), item).is_some() {
                            return Err(bad_request(format!("duplicate {flag}")));
                        }
                    }
                }
            }
        }
    }
    if let Some(argument) = positionals.get(positional)
        && matches!(argument.form, ArgumentForm::Words | ArgumentForm::Rest)
        && (!words.is_empty() || rest)
    {
        let value = match kind_of(description, &argument.name) {
            ValueKind::List(item) => Value::Array(
                words
                    .iter()
                    .map(|word| word_value(&item, word, &argument.name))
                    .collect::<Result<_, _>>()?,
            ),
            _ => Value::String(words.join(" ")),
        };
        fields.insert(argument.name.clone(), value);
    }
    let arguments = match request {
        Some(_) if !fields.is_empty() => {
            return Err(bad_request("--request cannot be mixed with named fields"));
        }
        Some(value) => value,
        None => {
            if let Some(missing) = positionals
                .iter()
                .find(|a| required(description, &a.name) && !fields.contains_key(&a.name))
            {
                return Err(bad_request(format!(
                    "missing {}",
                    missing.name.to_uppercase()
                )));
            }
            Value::Object(fields)
        }
    };
    Ok(ParsedCommand {
        request: RunnableRequest {
            operation: spec.name.clone(),
            arguments,
            request_id: id,
            deadline,
            budget_tokens,
            cursor,
            fresh,
            format: if json && command.is_some_and(|command| command.accepts(RequestOption::Format))
            {
                Format::Json
            } else {
                Format::Text
            },
        },
        kind: spec.kind.clone(),
        json,
        calling_process,
    })
}

/// The usage of one row: `read REF [--view VIEW] [--fresh]`.
pub(crate) fn usage(description: &OperationDescription, globals: &[ArgumentSpec]) -> String {
    let spec = &description.spec;
    let mut parts: Vec<String> = spec.command.clone();
    for argument in projection(description, globals) {
        let spec = &argument.spec;
        let name = spec.name.to_uppercase();
        let part = match spec.form {
            ArgumentForm::Positional => name,
            ArgumentForm::Words => format!("{name}..."),
            ArgumentForm::Rest => format!("-- {name}..."),
            ArgumentForm::Named => format!("{} {name}", spec.flag()),
            ArgumentForm::Repeated => format!("{} {name}...", spec.flag()),
            ArgumentForm::Flag => spec.flag(),
        };
        parts.push(if argument.required {
            part
        } else {
            format!("[{part}]")
        });
    }
    parts.join(" ")
}

// A displayed command must retain its shell meaning after controls become
// visible. JSON can represent those characters without putting them in shell words.
fn command_control(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
fn command_json(arguments: &Value) -> String {
    let mut out = String::new();
    for c in arguments.to_string().chars() {
        if command_control(c) {
            write!(out, "\\u{:04x}", c as u32).expect("writing to a String");
        } else {
            out.push(c);
        }
    }
    out
}

fn request_options(words: &mut Vec<String>, request: &RunnableRequest) {
    words.extend(["--request-id".into(), quote_argument(&request.request_id)]);
    match request.deadline {
        Deadline::Default => {}
        Deadline::None => words.extend(["--deadline".into(), "none".into()]),
        Deadline::Milliseconds(ms) => words.extend(["--deadline".into(), ms.to_string()]),
    }
    match request.budget_tokens {
        crate::TokenBudget::Default => {}
        crate::TokenBudget::Unlimited => words.extend(["--budget".into(), "none".into()]),
        crate::TokenBudget::Tokens(n) => words.extend(["--budget".into(), n.to_string()]),
    }
    if let Some(cursor) = &request.cursor {
        words.extend(["--cursor".into(), quote_argument(cursor)]);
    }
    if request.fresh {
        words.push("--fresh".into());
    }
    if request.format == Format::Json {
        words.push("--json".into());
    }
}

impl Forms {
    /// A runnable command line for `request`: its row's own argument forms
    /// when every field can be written that way, else `--request JSON`.
    /// Reading it back with `parse_cli` gives the same request.
    pub(crate) fn cli_command(&self, request: &RunnableRequest) -> Result<String, Failure> {
        let description = self
            .description(&request.operation)
            .ok_or_else(|| bad_request("unknown operation"))?;
        if description.cli_stdin {
            return Err(bad_request(format!(
                "{} reads its argument object from standard input",
                request.operation
            )));
        }
        if description.spec.command.is_empty() {
            return Err(bad_request(format!(
                "{} has no command-line surface",
                request.operation
            )));
        }
        if let Some(((_, field), steps)) = self.steps.iter().find(|((operation, _), steps)| {
            operation == &request.operation && steps.cli_selection.is_some()
        }) {
            return self.cli_line(description, request, field, steps);
        }
        let mut words = vec![quote_argument(&self.product)];
        words.extend(description.spec.command.iter().map(|s| quote_argument(s)));
        // Flags come before positionals: a positional that takes the rest of
        // the line would take any flag after it.
        let positionals =
            match natural_words(description, &request.arguments).filter(|(flags, words)| {
                !flags
                    .iter()
                    .chain(words)
                    .any(|word| word.chars().any(command_control))
            }) {
                Some((flags, positionals)) => {
                    words.extend(flags);
                    positionals
                }
                None => {
                    words.push("--request".into());
                    words.push(quote_argument(&command_json(&request.arguments)));
                    vec![]
                }
            };
        request_options(&mut words, request);
        if positionals.iter().any(|w| w.starts_with('-')) {
            words.push("--".into());
        }
        words.extend(positionals.iter().map(|w| quote_argument(w)));
        Ok(words.join(" "))
    }
    fn cli_line(
        &self,
        description: &OperationDescription,
        request: &RunnableRequest,
        step_field: &str,
        steps: &crate::StepDeclarations,
    ) -> Result<String, Failure> {
        let (selection_field, reference_field) =
            steps.cli_selection.as_ref().expect("declared line");
        let mut fields = request
            .arguments
            .as_object()
            .cloned()
            .ok_or_else(|| bad_request("line arguments must be an object"))?;
        let selection = fields
            .remove(selection_field)
            .filter(|value| !value.is_null());
        let references = fields
            .remove(reference_field)
            .unwrap_or_else(|| Value::Array(vec![]));
        let references = references
            .as_array()
            .ok_or_else(|| bad_request("line references must be an array"))?;
        if selection.is_some() && !references.is_empty() {
            return Err(bad_request("a line has a selection or named references"));
        }
        let steps_value = fields
            .remove(step_field)
            .unwrap_or_else(|| Value::Array(vec![]));
        let values = steps_value
            .as_array()
            .ok_or_else(|| bad_request("line steps must be an array"))?;
        omit_defaults(description, &mut fields);
        let (flags, positional) =
            natural_words(description, &Value::Object(fields)).ok_or_else(|| {
                bad_request("the line's options cannot be written as command-line arguments")
            })?;
        if !positional.is_empty() {
            return Err(bad_request("line options cannot take positional words"));
        }
        let mut words = vec![quote_argument(&self.product)];
        // Request options precede the selection so a verb's budget or cursor
        // cannot capture the request's own options.
        words.extend(flags);
        request_options(&mut words, request);
        if let Some(selection) = selection {
            let selection = selection
                .as_str()
                .ok_or_else(|| bad_request("line selection must be text"))?;
            words.push("--".into());
            words.push(quote_argument(selection));
        } else if !references.is_empty() {
            words.push("-".into());
        }
        for value in values {
            steps.validate_step(value)?;
            let verb = value["verb"].as_str().expect("validated step");
            let declaration = steps
                .verbs()
                .iter()
                .find(|step| step.verb() == verb)
                .expect("validated verb");
            let mut fields = value.as_object().expect("validated step").clone();
            fields.remove("verb");
            omit_defaults(&declaration.description, &mut fields);
            if fields.keys().any(|name| {
                declaration
                    .arguments()
                    .iter()
                    .any(|field| field.name == *name && !field.listed)
            }) {
                return Err(bad_request(format!(
                    "{verb} has options unavailable on the command line"
                )));
            }
            let (flags, positional) =
                natural_words(&declaration.description, &Value::Object(fields)).ok_or_else(
                    || {
                        bad_request(format!(
                            "{verb}'s options cannot be written as command-line arguments"
                        ))
                    },
                )?;
            words.push(quote_argument(verb));
            let forced = positional.iter().any(|word| {
                word.starts_with('-') || steps.verbs().iter().any(|step| step.verb() == word)
            });
            if forced {
                words.extend(flags);
                words.push("--".into());
                words.extend(positional.iter().map(|word| quote_argument(word)));
            } else {
                words.extend(positional.iter().map(|word| quote_argument(word)));
                words.extend(flags);
            }
        }
        let line = words.join(" ");
        if references.is_empty() {
            return Ok(line);
        }
        let references = references
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .filter(|text| !text.is_empty() && !text.contains(['\r', '\n']))
                    .map(quote_argument)
                    .ok_or_else(|| bad_request("line references must be text"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(format!("printf '%s\\n' {} | {line}", references.join(" ")))
    }
}

fn omit_defaults(description: &OperationDescription, fields: &mut Map<String, Value>) {
    fields.retain(|name, value| {
        let field = property(description, name);
        if field.is_none() {
            return true;
        }
        let required = description.input_schema["required"]
            .as_array()
            .is_some_and(|names| names.iter().any(|item| item == name));
        if value.is_null() && null_word(description, name).is_some() {
            return true;
        }
        if !required && (value.is_null() || value.as_array().is_some_and(Vec::is_empty)) {
            return false;
        }
        field.and_then(|field| field.get("default")) != Some(&*value)
    });
}

/// The request's fields as the row's own flags (quoted) and positional words
/// (unquoted); `None` when some field cannot be written that way and read
/// back the same.
fn natural_words(
    description: &OperationDescription,
    arguments: &Value,
) -> Option<(Vec<String>, Vec<String>)> {
    let object = arguments.as_object()?;
    let spec = &description.spec;
    let word = |name: &str, kind: &ValueKind, value: &Value| -> Option<String> {
        if value.is_null()
            && let Some(word) = null_word(description, name)
        {
            return Some(word.to_owned());
        }
        match (kind, value) {
            (ValueKind::Text, Value::String(text)) => Some(text.clone()),
            (ValueKind::Boolean, Value::Bool(flag)) => Some(flag.to_string()),
            (ValueKind::Json, value) => Some(value.to_string()),
            _ => None,
        }
    };
    let mut flags = vec![];
    for (name, value) in object {
        let argument = spec.argument(name);
        if argument.is_some_and(|a| a.calling_process) || property(description, name).is_none() {
            return None;
        }
        let form = argument.map_or(ArgumentForm::Named, |a| a.form);
        let flag = argument.map_or_else(
            || format!("--{}", name.replace('_', "-")),
            ArgumentSpec::flag,
        );
        let kind = kind_of(description, name);
        match form {
            ArgumentForm::Flag => match value {
                Value::Bool(true) => flags.push(flag),
                Value::Bool(false) => flags.push(format!("{flag}=false")),
                _ => return None,
            },
            ArgumentForm::Named => {
                let kind = match kind {
                    ValueKind::List(_) => ValueKind::Json,
                    kind => kind,
                };
                flags.extend([flag, quote_argument(&word(name, &kind, value)?)]);
            }
            ArgumentForm::Repeated => {
                let ValueKind::List(item) = &kind else {
                    return None;
                };
                let items = value.as_array().filter(|items| !items.is_empty())?;
                for item_value in items {
                    if argument
                        .and_then(|argument| argument.value_delimiter)
                        .is_some_and(|delimiter| {
                            item_value
                                .as_str()
                                .is_some_and(|text| text.contains(delimiter))
                        })
                    {
                        return None;
                    }
                    flags.extend([flag.clone(), quote_argument(&word(name, item, item_value)?)]);
                }
            }
            ArgumentForm::Positional | ArgumentForm::Words | ArgumentForm::Rest => {}
        }
    }
    let mut positional_words = vec![];
    let mut gap = false;
    for argument in spec.arguments.iter().filter(|a| is_positional(a.form)) {
        let Some(value) = object.get(&argument.name) else {
            gap = true;
            continue;
        };
        if gap {
            return None;
        }
        let kind = kind_of(description, &argument.name);
        match (&kind, argument.form) {
            (ValueKind::List(_), ArgumentForm::Positional) => {
                positional_words.push(value.to_string());
            }
            (ValueKind::List(item), _) => {
                let items = value.as_array().filter(|items| !items.is_empty())?;
                for item_value in items {
                    positional_words.push(word(&argument.name, item, item_value)?);
                }
            }
            _ => positional_words.push(word(&argument.name, &kind, value)?),
        }
    }
    Some((flags, positional_words))
}

/// One argument per property of a request type's JSON schema, in field
/// order, so a field is declared once, on its type. Its doc comment is its
/// help. How it is written on the command line is the schema key
/// `argument_form` (`positional`, `words`, `rest`, …, set with
/// `#[schemars(extend("argument_form" = "positional"))]`); without one a
/// boolean is a flag, a list a repeated `--name` whose values may also be
/// comma-separated, and anything else `--name VALUE`. The key `unlisted`
/// (`true`) leaves a field out of the MCP tool list. `calling_process` marks
/// every argument as acting on the calling machine and staying out of the
/// request. An `argument_form` that names no form is a typed failure.
pub fn arguments_from_schema(
    schema: &Value,
    calling_process: bool,
) -> Result<Vec<ArgumentSpec>, Failure> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    properties
        .iter()
        .map(|(name, property)| {
            let form = match property.get("argument_form") {
                Some(form) => serde_json::from_value(form.clone()).map_err(|error| {
                    bad_request(format!(
                        "{name}: argument_form {form} names no argument form: {error}"
                    ))
                })?,
                None => match single_type(property, schema) {
                    Some("boolean") => ArgumentForm::Flag,
                    Some("array") => ArgumentForm::Repeated,
                    _ => ArgumentForm::Named,
                },
            };
            let mut argument = ArgumentSpec::new(
                name.as_str(),
                form,
                property
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
            argument.calling_process = calling_process;
            argument.listed = property.get("unlisted") != Some(&Value::Bool(true));
            argument.value_delimiter = (form == ArgumentForm::Repeated).then_some(',');
            Ok(argument)
        })
        .collect()
}

/// The one JSON type a property holds apart from `null`, following `$ref`
/// into `$defs` and a single non-null `anyOf` branch.
fn single_type<'a>(schema: &'a Value, root: &'a Value) -> Option<&'a str> {
    let schema = resolve(schema, root);
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        let mut types = branches
            .iter()
            .filter_map(|branch| single_type(branch, root))
            .filter(|kind| *kind != "null");
        return match (types.next(), types.next()) {
            (Some(kind), None) => Some(kind),
            _ => None,
        };
    }
    match schema.get("type")? {
        Value::String(kind) => Some(kind),
        Value::Array(kinds) => {
            let mut kinds = kinds
                .iter()
                .filter_map(Value::as_str)
                .filter(|kind| *kind != "null");
            match (kinds.next(), kinds.next()) {
                (Some(kind), None) => Some(kind),
                _ => None,
            }
        }
        _ => None,
    }
}
