//! What a product declares about its operations, and the descriptions, tools
//! and forms every surface generates from it. Nothing here runs an operation.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationDescription {
    #[serde(flatten)]
    pub spec: OperationSpec,
    /// The CLI supplies the whole typed argument object on standard input.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cli_stdin: bool,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    /// The answer's schema.
    #[serde(rename = "outputSchema")]
    pub output_schema: Value,
}

/// What every surface needs to write a request back: the product name, the
/// rows' descriptions and the tool families. Shared with request contexts.
#[derive(Clone)]
pub(crate) struct Forms {
    pub(crate) product: String,
    pub(crate) descriptions: Vec<OperationDescription>,
    pub(crate) tools: Vec<ToolFamily>,
    pub(crate) options: Vec<crate::RequestOption>,
    pub(crate) cli_globals: Vec<ArgumentSpec>,
    pub(crate) tool_defaults: BTreeMap<String, String>,
    pub(crate) steps: BTreeMap<(String, String), crate::StepDeclarations>,
    /// `(operation, argument)`: the access a call needs beyond its row's own
    /// when that argument's value passes the test.
    pub(crate) argument_access: BTreeMap<(String, String), ArgumentAccess>,
}

/// The access an argument may need, and the test of its value that says
/// when it does.
#[derive(Clone, Copy)]
pub(crate) struct ArgumentAccess {
    pub(crate) access: Access,
    pub(crate) needs: fn(&Value) -> bool,
}
impl Forms {
    pub(crate) fn description(&self, name: &str) -> Option<&OperationDescription> {
        self.descriptions.iter().find(|d| d.spec.name == name)
    }
}

/// A product declares its own budgets. No deadline is a universal size limit.
#[derive(Clone, Debug, Default)]
pub struct Deadlines([Option<Duration>; LatencyClass::ALL.len()]);
impl Deadlines {
    pub fn set(&mut self, class: LatencyClass, deadline: Option<Duration>) {
        self.0[class.index()] = deadline;
    }
    pub fn get(&self, class: LatencyClass) -> Option<Duration> {
        self.0[class.index()]
    }
}

/// The words the command line keeps for itself on every row.
pub(crate) const GLOBAL_FLAGS: [&str; 7] = [
    "json",
    "deadline",
    "request-id",
    "request",
    "budget",
    "cursor",
    "fresh",
];

/// Immutable declarations, schemas and presentation, independent of handlers.
pub struct OperationDeclarations {
    pub(crate) forms: Arc<Forms>,
    /// Each row's answer renderer, in declaration order; none for a local row.
    renderers: Vec<Option<Renderer>>,
    pub(super) deadlines: Deadlines,
    failure_codes: BTreeMap<String, FailureKind>,
    state_ids: BTreeMap<String, StateIds>,
}

struct StateIds {
    predicate: fn(&Value) -> bool,
    generate: fn() -> String,
}
type Renderer =
    Box<dyn Fn(Value, Option<TextStyle>) -> Result<Option<String>, Failure> + Send + Sync>;
/// Builds the declaration owner before real runtime handlers are bound.
pub struct DeclarationsBuilder {
    pub(crate) declarations: OperationDeclarations,
}
impl std::ops::Deref for DeclarationsBuilder {
    type Target = OperationDeclarations;
    fn deref(&self) -> &Self::Target {
        &self.declarations
    }
}
impl OperationDeclarations {
    pub fn builder(product: impl Into<String>, deadlines: Deadlines) -> DeclarationsBuilder {
        DeclarationsBuilder {
            declarations: Self {
                forms: Arc::new(Forms {
                    product: product.into(),
                    descriptions: vec![],
                    tools: vec![],
                    options: vec![],
                    cli_globals: vec![],
                    tool_defaults: BTreeMap::new(),
                    steps: BTreeMap::new(),
                    argument_access: BTreeMap::new(),
                }),
                renderers: vec![],
                deadlines,
                state_ids: BTreeMap::new(),
                failure_codes: BTreeMap::from([(
                    crate::DEADLINE_EXCEEDED.to_owned(),
                    FailureKind::Timeout,
                )]),
            },
        }
    }
    pub(crate) fn state_request_id(&self, operation: &str, arguments: &Value) -> Option<String> {
        let ids = self.state_ids.get(operation)?;
        ((ids.predicate)(arguments) && self.forms.sets_state(operation, arguments))
            .then(ids.generate)
    }
    pub fn product(&self) -> &str {
        &self.forms.product
    }
    pub fn tools(&self) -> &[ToolFamily] {
        &self.forms.tools
    }
    /// Text options owned by the calling process, available on every CLI row.
    pub fn cli_globals(&self) -> &[ArgumentSpec] {
        &self.forms.cli_globals
    }
    pub fn accepts(&self, option: crate::RequestOption) -> bool {
        self.forms.options.contains(&option)
    }
    pub fn descriptions(&self) -> &[OperationDescription] {
        &self.forms.descriptions
    }
    /// The named operation's spec, borrowed from the declarations without cloning.
    pub fn spec_named(&self, name: &str) -> Option<&OperationSpec> {
        self.forms.description(name).map(|d| &d.spec)
    }
    pub(super) fn index(&self, name: &str) -> Option<usize> {
        self.forms
            .descriptions
            .iter()
            .position(|d| d.spec.name == name)
    }
    /// Declared timing metadata for connecting. Runtime read policy
    /// may choose a different default after decoding the typed request.
    pub fn deadline(&self, request: &RunnableRequest) -> Option<Duration> {
        self.spec_named(&request.operation)
            .and_then(|spec| request.deadline.duration(self.deadlines.get(spec.latency)))
    }
    /// Connecting and readiness only; not an accepted request's reply timeout.
    pub fn connection_timeout(&self, request: &RunnableRequest) -> Option<Duration> {
        self.deadline(request)
            .and_then(|d| d.checked_add(Duration::from_millis(50)))
    }
    pub(crate) fn forms(&self) -> &Arc<Forms> {
        &self.forms
    }
    fn answer_renderer(&self, operation: &str) -> Result<&Renderer, Failure> {
        let index = self
            .index(operation)
            .ok_or_else(|| bad_request(format!("{operation} has no answer to render")))?;
        self.renderers[index]
            .as_ref()
            .ok_or_else(|| bad_request(format!("{operation} has no answer to render")))
    }
    /// Decode a response through its declared type without rendering text or
    /// modifying the original answer or envelope. Failures carry no response value.
    pub fn validate_answer(&self, operation: &str, answer: &Answer<Value>) -> Result<(), Failure> {
        let renderer = self.answer_renderer(operation)?;
        if let Some(value) = answer.value() {
            renderer(value.clone(), None)?;
        }
        Ok(())
    }
    /// Render an answer without constructing or binding a handler.
    pub fn render_text(
        &self,
        operation: &str,
        answer: &Answer<Value>,
        style: TextStyle,
    ) -> Result<String, Failure> {
        let error_line = |error: &Failure| failure_line("error", error);
        let rendered = |value: &Value| {
            self.answer_renderer(operation)?(value.clone(), Some(style))
                .map(|text| text.expect("text style requests rendering"))
        };
        match &answer.outcome {
            Outcome::Error(error) => Ok(error_line(error)),
            // What completed, then the failure that stopped the rest.
            Outcome::ErrorAfter { value, error } if !operation.is_empty() => {
                Ok(rendered(value)? + &error_line(error))
            }
            Outcome::ErrorAfter { error, .. } => Ok(error_line(error)),
            Outcome::Ok(value) | Outcome::Empty(value) | Outcome::Degraded { value, .. } => {
                rendered(value)
            }
        }
    }
    pub(super) fn checked_failure(
        &self,
        error: Failure,
        spec: &OperationSpec,
        native: bool,
    ) -> Failure {
        if error
            .code
            .as_ref()
            .is_some_and(|code| match self.failure_codes.get(code) {
                Some(kind) => *kind != error.kind,
                None => !native,
            })
        {
            return Failure::new(
                FailureKind::Io,
                "operation returned an unregistered or misclassified product failure code",
            );
        }
        let infrastructure = matches!(
            error.kind,
            FailureKind::BadRequest
                | FailureKind::Timeout
                | FailureKind::Cancelled
                | FailureKind::Conflict
                | FailureKind::Io
        );
        if !infrastructure && !spec.failures.contains(&error.kind) {
            return Failure::new(
                FailureKind::Io,
                format!(
                    "operation {} returned undeclared failure {}",
                    spec.name,
                    error.kind.name()
                ),
            );
        }
        error
    }
}
impl DeclarationsBuilder {
    pub fn finish(self) -> Arc<OperationDeclarations> {
        Arc::new(self.declarations)
    }
    /// Generate a fresh implicit HTTP or MCP ID for writes setting state.
    /// Return true from `predicate` only for arguments whose direct writes
    /// all set state and succeed when repeated. In step lists
    /// every writing verb must also opt in with [`crate::StepDeclarations::sets_state`].
    /// Reads, mixed calls and explicit retries keep their ordinary identities.
    pub fn state_request_ids(
        &mut self,
        operation: &str,
        predicate: fn(&Value) -> bool,
        generate: fn() -> String,
    ) -> Result<(), Failure> {
        if self.spec_named(operation).is_none() {
            return Err(bad_request(format!("unknown operation {operation}")));
        }
        if self.state_ids.contains_key(operation) {
            return Err(bad_request(format!(
                "{operation} already declares state request IDs"
            )));
        }
        self.declarations.state_ids.insert(
            operation.to_owned(),
            StateIds {
                predicate,
                generate,
            },
        );
        Ok(())
    }
    /// Declare one optional text-valued CLI option for the calling process.
    /// Names use underscores; their flags use hyphens. Values never enter a request.
    pub fn declare_cli_global(
        &mut self,
        name: impl Into<String>,
        help: impl Into<String>,
    ) -> Result<(), Failure> {
        let argument = ArgumentSpec::new(name, ArgumentForm::Named, help).calling_process();
        if !valid_word(&argument.name, '_')
            || GLOBAL_FLAGS.contains(&argument.flag().trim_start_matches('-'))
            || self
                .cli_globals()
                .iter()
                .any(|other| other.name == argument.name)
        {
            return Err(bad_request(format!(
                "CLI global {} is not a free name",
                argument.name
            )));
        }
        for description in self
            .descriptions()
            .iter()
            .filter(|d| !d.spec.command.is_empty())
        {
            crate::arguments::check_globals(description, std::slice::from_ref(&argument))?;
        }
        Arc::make_mut(&mut self.declarations.forms)
            .cli_globals
            .push(argument);
        Ok(())
    }
    /// Declare an MCP tool before registering its rows.
    pub fn declare_tool(&mut self, tool: ToolFamily) -> Result<(), Failure> {
        if !valid_word(&tool.name, '_') || tool.description.is_empty() {
            return Err(bad_request("a tool needs a name and a description"));
        }
        if self
            .declarations
            .forms
            .tools
            .iter()
            .any(|t| t.name == tool.name)
        {
            return Err(bad_request(format!("tool {} is declared twice", tool.name)));
        }
        Arc::make_mut(&mut self.declarations.forms).tools.push(tool);
        Ok(())
    }
    /// Select the operation used when a call to this MCP family omits it.
    /// Both the family and its member operation must already be declared.
    pub fn set_tool_default(&mut self, tool: &str, operation: &str) -> Result<(), Failure> {
        if self.spec_named(operation).and_then(OperationSpec::tool) != Some(tool) {
            return Err(bad_request(format!(
                "{operation} is not an operation of tool {tool}"
            )));
        }
        Arc::make_mut(&mut self.declarations.forms)
            .tool_defaults
            .insert(tool.to_owned(), operation.to_owned());
        Ok(())
    }
    /// A call to `operation` whose `argument` passes `needs` needs `access`,
    /// more than the row's own: a setting's value writes where reading the
    /// setting does not. The test sees the argument's value, null when the
    /// call leaves it out. Tools at or above the row's own tool offer the
    /// argument and refuse such a call without the access; a tool below the
    /// row's own tool but at or above its access offers the row without the
    /// arguments that may need more.
    pub fn declare_argument_access(
        &mut self,
        operation: &str,
        argument: &str,
        access: Access,
        needs: fn(&Value) -> bool,
    ) -> Result<(), Failure> {
        let description = self
            .forms
            .description(operation)
            .ok_or_else(|| bad_request(format!("unknown operation {operation}")))?;
        let spec = &description.spec;
        if spec.tool().is_none() {
            return Err(bad_request(format!("{operation} is not offered by a tool")));
        }
        if description.input_schema["properties"]
            .get(argument)
            .is_none()
        {
            return Err(bad_request(format!(
                "{operation} has no argument {argument}"
            )));
        }
        if access <= spec.access {
            return Err(bad_request(format!(
                "{operation} already needs {} access",
                spec.access.name()
            )));
        }
        Arc::make_mut(&mut self.declarations.forms)
            .argument_access
            .insert(
                (operation.to_owned(), argument.to_owned()),
                ArgumentAccess { access, needs },
            );
        Ok(())
    }
    /// Serve a request option on every row: tools offer it, and dispatch
    /// takes it. A table serves only `request_id` and `deadline` until it
    /// names more.
    pub fn accept(&mut self, option: crate::RequestOption) {
        let options = &mut Arc::make_mut(&mut self.declarations.forms).options;
        if !options.contains(&option) {
            options.push(option);
            options.sort();
        }
    }
    /// Register each precise product code once, at table construction.
    pub fn register_failure_code(
        &mut self,
        code: impl Into<String>,
        kind: FailureKind,
    ) -> Result<(), Failure> {
        let code = code.into();
        if code.is_empty() {
            return Err(bad_request("failure code must not be empty"));
        }
        if let Some(existing) = self.declarations.failure_codes.get(&code) {
            if *existing == kind {
                return Ok(());
            }
            return Err(bad_request(format!(
                "failure code {code} already has a different classification"
            )));
        }
        self.declarations.failure_codes.insert(code, kind);
        Ok(())
    }
    pub fn declare<A: JsonSchema, R: Serialize + DeserializeOwned + JsonSchema + 'static>(
        &mut self,
        spec: OperationSpec,
        render: fn(&R, TextStyle) -> String,
    ) -> Result<(), Failure> {
        if !matches!(spec.kind, OperationKind::Request { .. }) {
            return Err(bad_request("request declaration needs a request kind"));
        }
        self.declare_request::<A, R>(spec, false, render)
    }

    /// A CLI request whose complete typed argument object is read from stdin
    /// by the calling process. The CLI parses its options from argv.
    pub fn declare_stdin<A: JsonSchema, R: Serialize + DeserializeOwned + JsonSchema + 'static>(
        &mut self,
        spec: OperationSpec,
        render: fn(&R, TextStyle) -> String,
    ) -> Result<(), Failure> {
        if !matches!(spec.kind, OperationKind::Request { tool: None })
            || spec.http_route.is_some()
            || spec.command.is_empty()
            || spec
                .arguments
                .iter()
                .any(|argument| !argument.calling_process)
        {
            return Err(bad_request(
                "stdin requires a CLI-only request without argument flags",
            ));
        }
        self.declare_request::<A, R>(spec, true, render)
    }

    fn declare_request<A: JsonSchema, R: Serialize + DeserializeOwned + JsonSchema + 'static>(
        &mut self,
        spec: OperationSpec,
        cli_stdin: bool,
        render: fn(&R, TextStyle) -> String,
    ) -> Result<(), Failure> {
        self.add(
            OperationDescription {
                spec,
                cli_stdin,
                input_schema: schema_for!(A).to_value(),
                output_schema: schema_for!(Answer<R>).to_value(),
            },
            Some(renderer(render)),
        )
    }
    pub fn declare_local<A: JsonSchema>(&mut self, spec: OperationSpec) -> Result<(), Failure> {
        if spec.kind != OperationKind::Local {
            return Err(bad_request("local declaration needs a local kind"));
        }
        self.add(
            OperationDescription {
                spec,
                cli_stdin: false,
                input_schema: schema_for!(A).to_value(),
                output_schema: Value::Bool(true),
            },
            None,
        )
    }
    fn add(
        &mut self,
        description: OperationDescription,
        renderer: Option<Renderer>,
    ) -> Result<(), Failure> {
        let spec = &description.spec;
        let product = &self.declarations.forms.product;
        if !valid_word(&product.replace('_', "-"), '-')
            || spec.name.is_empty()
            || (spec.kind == OperationKind::Local && spec.command.is_empty())
            || spec.command.iter().any(|word| !valid_word(word, '-'))
            || spec.summary.is_empty()
            || spec.reason.is_empty()
        {
            return Err(bad_request(
                "operation needs a name, valid command words, summary and reason",
            ));
        }
        match (&spec.kind, &spec.http_route) {
            (_, None) => {}
            (OperationKind::Local, Some(_)) => {
                return Err(bad_request(format!(
                    "local operation {} has no HTTP route",
                    spec.name
                )));
            }
            (_, Some(route))
                if route.starts_with('/')
                    && !route.starts_with("//")
                    && !route.contains(['?', '#', '\r', '\n'])
                    && !matches!(route.as_str(), "/v1" | "/v1/commands") => {}
            _ => {
                return Err(bad_request(format!(
                    "operation {} needs an origin-relative HTTP route",
                    spec.name
                )));
            }
        }
        for existing in &self.declarations.forms.descriptions {
            let other = &existing.spec;
            if other.name == spec.name
                || (!spec.command.is_empty() && other.command == spec.command)
                || (other.http_route.is_some() && other.http_route == spec.http_route)
            {
                return Err(bad_request(format!(
                    "operation {} collides with {}",
                    spec.name, other.name
                )));
            }
        }
        if let OperationKind::Request { tool: Some(tool) } = &spec.kind {
            let Some(family) = self
                .declarations
                .forms
                .tools
                .iter()
                .find(|t| &t.name == tool)
            else {
                return Err(bad_request(format!(
                    "operation {} names undeclared tool {tool}",
                    spec.name
                )));
            };
            if spec.access > family.access {
                return Err(bad_request(format!(
                    "tool {tool} has {} access and cannot hold {}, which needs {}",
                    family.access.name(),
                    spec.name,
                    spec.access.name()
                )));
            }
        }
        if !spec.command.is_empty() {
            crate::arguments::check_arguments(&description, true)?;
            crate::arguments::check_globals(&description, self.cli_globals())?;
        }
        Arc::make_mut(&mut self.declarations.forms)
            .descriptions
            .push(description);
        self.declarations.renderers.push(renderer);
        Ok(())
    }
}
fn renderer<R: DeserializeOwned + 'static>(render: fn(&R, TextStyle) -> String) -> Renderer {
    Box::new(move |value, style| {
        serde_json::from_value::<R>(value)
            .map(|typed| style.map(|style| render(&typed, style)))
            .map_err(|error| Failure::new(FailureKind::Io, error.to_string()))
    })
}
