//! Typed verb declarations for the steps of a product's command line.
//! The shared line scanner splits steps; these declarations own each step's words
//! and options, its JSON validation, and its help signature.
use crate::arguments::{ArgumentScope, check_arguments, parse_arguments, schema_has_type};
use crate::{
    Access, ArgumentForm, ArgumentSpec, DeclarationsBuilder, Failure, OperationDeclarations,
    OperationDescription, OperationKind, OperationSpec, bad_request,
};
use schemars::{JsonSchema, schema_for};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;

/// One verb's fields, typed schema and argument forms, the access a request
/// holding it needs, and whether an agent's tool offers it.
#[derive(Clone)]
pub struct StepDeclaration {
    pub(crate) description: OperationDescription,
    pub(crate) validate: fn(Value) -> Result<(), Failure>,
    pub(crate) access: Access,
    pub(crate) agents: bool,
    sets_state: bool,
}

/// The verbs accepted by one operation's steps argument.
#[derive(Clone, Default)]
pub struct StepDeclarations {
    pub(crate) verbs: Vec<StepDeclaration>,
    pub(crate) cli_selection: Option<(String, String)>,
    pub(crate) line_options: Vec<LineOption>,
}

/// An option of a whole line rather than of one step, declared once at the
/// request level beside its selection: `--all` and `--dry-run` on the
/// command line, `all` and `dry_run` in the request's arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LineOption {
    /// Every row a selection matches, which a multi-row write needs.
    All,
    /// Resolve the rows and say what each step would do, writing nothing.
    DryRun,
}

impl LineOption {
    /// The request field.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::DryRun => "dry_run",
        }
    }
    /// The option's flag declaration.
    pub fn argument(self) -> ArgumentSpec {
        ArgumentSpec::new(
            self.name(),
            ArgumentForm::Flag,
            match self {
                Self::All => "act on every matched row",
                Self::DryRun => "say what each step would do without doing it",
            },
        )
    }
    /// Whether the option is set in a request's arguments.
    pub fn given(self, arguments: &Value) -> bool {
        arguments.get(self.name()) == Some(&Value::Bool(true))
    }
}

impl StepDeclaration {
    /// The verb as written in a step's `verb` field.
    pub fn verb(&self) -> &str {
        &self.description.spec.name
    }
    /// The field declarations in signature order.
    pub fn arguments(&self) -> &[ArgumentSpec] {
        &self.description.spec.arguments
    }
    /// The full typed schema, excluding the step's `verb` field.
    pub fn input_schema(&self) -> &Value {
        &self.description.input_schema
    }
    /// The access a request holding this verb needs.
    pub fn access(&self) -> Access {
        self.access
    }
    /// Whether an MCP tool offers this verb; a verb only a person runs is
    /// offered by none.
    pub fn offered_to_agents(&self) -> bool {
        self.agents
    }
}

impl StepDeclarations {
    /// Render this operation as one selection followed by its declared verbs.
    /// Products retain selection resolution and calling-process behavior.
    pub fn cli_selection(
        mut self,
        selection: impl Into<String>,
        references: impl Into<String>,
    ) -> Self {
        self.cli_selection = Some((selection.into(), references.into()));
        self
    }
    /// Declare options of the whole line. Each is a boolean field of the
    /// operation's request; `declare_steps` adds its flag where the row
    /// does not declare one already.
    pub fn line_options(mut self, options: &[LineOption]) -> Self {
        for option in options {
            if !self.line_options.contains(option) {
                self.line_options.push(*option);
            }
        }
        self
    }
    /// The declarations in help and schema order.
    pub fn verbs(&self) -> &[StepDeclaration] {
        &self.verbs
    }
}

impl StepDeclaration {
    /// The first sentence of the verb's help: its step type's doc comment,
    /// after a leading `` `verb WORDS`: `` that names it.
    pub fn sentence(&self) -> String {
        let help = self.input_schema()["description"]
            .as_str()
            .unwrap_or_default();
        let help = help.split_once("`: ").map_or(help, |(_, rest)| rest);
        let help = help.split("\n\n").next().unwrap_or(help).replace('\n', " ");
        match help.find(". ") {
            Some(end) => help[..=end].to_owned(),
            None => help,
        }
    }
    /// A one-line signature, with optional fields followed by `?`.
    pub fn signature(&self) -> String {
        let fields = crate::arguments::projection(&self.description, &[])
            .into_iter()
            .filter(|argument| argument.spec.listed)
            .map(|argument| {
                format!(
                    "{}{}",
                    argument.spec.name,
                    if argument.required { "" } else { "?" }
                )
            })
            .collect::<Vec<_>>();
        format!("{}({})", self.verb(), fields.join(", "))
    }
}

impl StepDeclarations {
    /// Declare one verb's typed fields and the access a request holding it
    /// needs. Positional fields each take one word; flags use hyphens on the
    /// CLI and field names use underscores in JSON.
    pub fn declare<A: DeserializeOwned + JsonSchema>(
        &mut self,
        verb: impl Into<String>,
        access: Access,
        arguments: Vec<ArgumentSpec>,
    ) -> Result<(), Failure> {
        let verb = verb.into();
        if !crate::operation::valid_word(&verb, '-')
            || self.verbs.iter().any(|entry| entry.verb() == verb)
        {
            return Err(bad_request(format!(
                "step verb {verb:?} is not a free name"
            )));
        }
        let mut spec = OperationSpec::request(&verb, &[], "", &verb, &verb);
        spec.kind = OperationKind::Local;
        spec.arguments = arguments;
        let description = OperationDescription {
            spec,
            cli_stdin: false,
            input_schema: schema_for!(A).to_value(),
            output_schema: Value::Bool(true),
        };
        let Some(properties) = description.input_schema["properties"].as_object() else {
            return Err(bad_request("step arguments must be an object"));
        };
        if properties.contains_key("verb")
            || properties
                .keys()
                .any(|name| !crate::operation::valid_word(name, '_'))
        {
            return Err(bad_request(
                "step fields use underscore names and reserve verb",
            ));
        }
        if description.spec.arguments.iter().any(|argument| {
            argument.calling_process
                || matches!(argument.form, ArgumentForm::Words | ArgumentForm::Rest)
        }) {
            return Err(bad_request(
                "step positionals take one word; options belong to the step",
            ));
        }
        check_arguments(&description, false)?;
        self.verbs.push(StepDeclaration {
            description,
            validate: |value| {
                serde_json::from_value::<A>(value)
                    .map(|_| ())
                    .map_err(|error| bad_request(error.to_string()))
            },
            access,
            agents: true,
            sets_state: false,
        });
        Ok(())
    }

    /// Mark a declared verb as one only a person runs: no MCP tool offers
    /// it, and a tool call holding it is refused.
    pub fn person_only(&mut self, verb: &str) -> Result<(), Failure> {
        self.named_mut(verb)?.agents = false;
        Ok(())
    }

    /// Mark a write whose repetition sets the same state and succeeds.
    /// The operation must also declare [`DeclarationsBuilder::state_request_ids`].
    pub fn sets_state(&mut self, verb: &str) -> Result<(), Failure> {
        let entry = self.named_mut(verb)?;
        if entry.access == Access::Read {
            return Err(bad_request(format!("{verb} is a read")));
        }
        entry.sets_state = true;
        Ok(())
    }

    fn named_mut(&mut self, verb: &str) -> Result<&mut StepDeclaration, Failure> {
        self.verbs
            .iter_mut()
            .find(|entry| entry.verb() == verb)
            .ok_or_else(|| bad_request(format!("unknown step {verb:?}")))
    }

    fn named(&self, verb: &str) -> Result<&StepDeclaration, Failure> {
        self.verbs
            .iter()
            .find(|entry| entry.verb() == verb)
            .ok_or_else(|| {
                bad_request(format!(
                    "unknown step {verb:?}; use {}",
                    self.verbs
                        .iter()
                        .map(StepDeclaration::verb)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
    }

    /// Parse words separated from the line by `split_step` or another caller.
    /// Returns the MCP/HTTP object, including `verb`, after typed validation.
    pub fn parse_step(&self, verb: &str, words: &[String]) -> Result<Value, Failure> {
        let declaration = self.named(verb)?;
        let parsed = parse_arguments(&declaration.description, words, "", ArgumentScope::Step)
            .map_err(|mut failure| {
                failure.hint = Some(declaration.signature());
                failure
            })?;
        self.finish_step(verb, parsed.request.arguments)
    }

    /// Decode the flat query fields of one step. The caller selects which
    /// verbs a GET allows and keeps operation and envelope options separate.
    pub fn parse_http_step(
        &self,
        verb: &str,
        pairs: &[(String, String)],
    ) -> Result<Value, Failure> {
        let declaration = self.named(verb)?;
        let mut fields = serde_json::Map::new();
        for (name, text) in pairs {
            crate::arguments::http_argument(&declaration.description, &mut fields, name, text)?;
        }
        self.finish_step(verb, Value::Object(fields))
    }

    fn finish_step(&self, verb: &str, mut step: Value) -> Result<Value, Failure> {
        step.as_object_mut()
            .expect("parsed fields are an object")
            .insert("verb".into(), verb.into());
        self.validate_step(&step)?;
        Ok(step)
    }

    /// Validate one JSON step against its own verb, including unknown fields.
    /// The product retains the original value and decodes its own request.
    pub fn validate_step(&self, step: &Value) -> Result<(), Failure> {
        let object = step
            .as_object()
            .ok_or_else(|| bad_request("a step must be an object"))?;
        let verb = object
            .get("verb")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_request("a step needs a text verb"))?;
        let declaration = self.named(verb)?;
        let properties = declaration.input_schema()["properties"]
            .as_object()
            .expect("declared object");
        if let Some(name) = object
            .keys()
            .find(|name| name.as_str() != "verb" && !properties.contains_key(*name))
        {
            return Err(bad_request(format!("{verb}: unknown argument {name}"))
                .with_hint(declaration.signature()));
        }
        let mut fields = object.clone();
        fields.remove("verb");
        (declaration.validate)(Value::Object(fields)).map_err(|failure| {
            bad_request(format!("{verb}: {}", failure.message)).with_hint(declaration.signature())
        })
    }

    /// Small tool-list schema for a tool of `access`: the verbs offered to
    /// agents at or below it are closed; each verb validates its fields.
    pub fn input_schema(&self, access: Access) -> Value {
        let verbs: Vec<&str> = self
            .verbs
            .iter()
            .filter(|entry| entry.agents && entry.access <= access)
            .map(StepDeclaration::verb)
            .collect();
        json!({"type": "array", "items": {"type": "object", "properties": {"verb": {"enum": verbs }}, "required": ["verb"]}})
    }
}

impl DeclarationsBuilder {
    /// Attach a verb catalog to an existing array argument, without changing
    /// the operation's typed request or the product's line splitter.
    pub fn declare_steps(
        &mut self,
        operation: &str,
        argument: &str,
        steps: StepDeclarations,
    ) -> Result<(), Failure> {
        let description = self
            .forms()
            .description(operation)
            .ok_or_else(|| bad_request(format!("unknown operation {operation}")))?;
        let field = description.input_schema["properties"]
            .get(argument)
            .ok_or_else(|| bad_request(format!("{operation} has no argument {argument}")))?;
        let array = schema_has_type(field, &description.input_schema, "array");
        if !array || steps.verbs.is_empty() {
            return Err(bad_request(
                "steps need an array argument and at least one verb",
            ));
        }
        if let Some((selection, references)) = &steps.cli_selection {
            let properties = &description.input_schema["properties"];
            if selection == references
                || selection == argument
                || references == argument
                || !properties.get(selection).is_some_and(|field| {
                    schema_has_type(field, &description.input_schema, "string")
                })
                || !properties
                    .get(references)
                    .is_some_and(|field| schema_has_type(field, &description.input_schema, "array"))
            {
                return Err(bad_request(
                    "a command line needs distinct selection, reference-list and step-list fields",
                ));
            }
            if self.forms().steps.iter().any(|((row, _), declarations)| {
                row == operation && declarations.cli_selection.is_some()
            }) {
                return Err(bad_request("an operation has one command line"));
            }
        }
        let key = (operation.to_owned(), argument.to_owned());
        if self.forms().steps.contains_key(&key) {
            return Err(bad_request(format!(
                "{operation}.{argument} has step declarations already"
            )));
        }
        let mut description = description.clone();
        for option in &steps.line_options {
            let field = &description.input_schema["properties"][option.name()];
            if !schema_has_type(field, &description.input_schema, "boolean") {
                return Err(bad_request(format!(
                    "{operation} needs a boolean {} field for its line option",
                    option.name()
                )));
            }
            match description.spec.argument(option.name()) {
                Some(declared) if declared.form != ArgumentForm::Flag => {
                    return Err(bad_request(format!(
                        "{operation}: line option {} is a flag",
                        option.name()
                    )));
                }
                Some(_) => {}
                None => description.spec.arguments.push(option.argument()),
            }
        }
        if !description.spec.command.is_empty() {
            check_arguments(&description, true)?;
        }
        let forms = Arc::make_mut(&mut self.declarations.forms);
        *forms
            .descriptions
            .iter_mut()
            .find(|row| row.spec.name == operation)
            .expect("declared operation") = description;
        forms.steps.insert(key, steps);
        Ok(())
    }
}

impl OperationDeclarations {
    /// The catalog attached to one operation argument.
    pub fn steps(&self, operation: &str, argument: &str) -> Option<&StepDeclarations> {
        self.forms()
            .steps
            .get(&(operation.to_owned(), argument.to_owned()))
    }

    /// Whether `option` is declared for `operation`'s line and set in
    /// `arguments`.
    pub fn line_option(&self, operation: &str, option: LineOption, arguments: &Value) -> bool {
        self.forms()
            .steps
            .iter()
            .any(|((row, _), steps)| row == operation && steps.line_options.contains(&option))
            && option.given(arguments)
    }

    /// The access a call needs beyond its row's own: the highest of its
    /// steps' verbs and of the arguments it gives that declare more.
    pub(crate) fn call_access(&self, operation: &str, arguments: &Value) -> Access {
        self.forms().call_access(operation, arguments)
    }

    pub(crate) fn validate_steps(&self, operation: &str, arguments: &Value) -> Result<(), Failure> {
        for ((row, argument), steps) in &self.forms().steps {
            if row != operation {
                continue;
            }
            let Some(value) = arguments.get(argument) else {
                continue;
            };
            let description = self
                .forms()
                .description(operation)
                .expect("declared operation");
            if value.is_null()
                && schema_has_type(
                    &description.input_schema["properties"][argument],
                    &description.input_schema,
                    "null",
                )
            {
                continue;
            }
            let values = value
                .as_array()
                .ok_or_else(|| bad_request(format!("{argument} must be an array")))?;
            for (index, step) in values.iter().enumerate() {
                steps.validate_step(step).map_err(|mut failure| {
                    failure.message = format!("{argument}[{index}]: {}", failure.message);
                    failure
                })?;
            }
        }
        Ok(())
    }
}

impl crate::operation::Forms {
    /// The declared steps of `operation` in `arguments`. Unknown verbs are
    /// skipped; validation refuses them.
    fn declared_steps<'a>(
        &'a self,
        operation: &'a str,
        arguments: &'a Value,
    ) -> impl Iterator<Item = &'a StepDeclaration> + 'a {
        self.steps
            .iter()
            .filter(move |((row, _), _)| row == operation)
            .flat_map(move |((_, argument), steps)| {
                arguments
                    .get(argument)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|step| step.get("verb").and_then(Value::as_str))
                    .filter_map(|verb| steps.verbs.iter().find(|entry| entry.verb() == verb))
            })
    }

    fn argument_access(&self, operation: &str, arguments: &Value) -> Access {
        self.argument_access
            .iter()
            .filter(|((row, argument), declared)| {
                row == operation
                    && (declared.needs)(arguments.get(argument).unwrap_or(&Value::Null))
            })
            .map(|(_, declared)| declared.access)
            .max()
            .unwrap_or(Access::Read)
    }

    pub(crate) fn call_access(&self, operation: &str, arguments: &Value) -> Access {
        self.declared_steps(operation, arguments)
            .map(StepDeclaration::access)
            .fold(self.argument_access(operation, arguments), Access::max)
    }

    pub(crate) fn sets_state(&self, operation: &str, arguments: &Value) -> bool {
        let mut writes = self
            .description(operation)
            .is_some_and(|row| row.spec.access > Access::Read)
            || self.argument_access(operation, arguments) > Access::Read;
        for step in self.declared_steps(operation, arguments) {
            if step.access > Access::Read {
                if !step.sets_state {
                    return false;
                }
                writes = true;
            }
        }
        writes
    }

    /// The first step of a request that no agent's tool offers.
    pub(crate) fn person_only_step<'a>(
        &'a self,
        operation: &'a str,
        arguments: &'a Value,
    ) -> Option<&'a str> {
        self.declared_steps(operation, arguments)
            .find(|entry| !entry.agents)
            .map(StepDeclaration::verb)
    }
}
