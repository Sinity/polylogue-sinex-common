//! MCP tools grouped from the operation table, and the text an agent reads.
//!
//! Each declared tool is an access tier: it offers the request rows that name
//! it and every row of a tool with lower access, a higher tool's row without
//! the arguments that need more than its access, and the step verbs at or
//! below its access. Its input schema is generated small: `operation` names
//! the row, `arguments` is the rows' fields merged into one flat object, and
//! the request options follow. Its hints come from its access.
//! Tools carry no output schema; `answer_schema` serves the answer's once.
//! Stream and local rows are not tools.
use crate::RequestOption;

/// An answer as a surface shows it: the answer (its envelope completed by
/// rendering), the value's text, and the envelope's lines.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedAnswer {
    pub answer: Answer<Value>,
    pub value_text: String,
    pub footer: String,
}
use crate::operation::{Forms, terminal_text};
use crate::{
    Access, Answer, Caller, CancellationToken, Deadline, Failure, FailureKind, Format, LeftOut,
    OperationDeclarations, OperationDescription, OperationTable, Outcome, RunnableRequest,
    Suggestion, TextStyle, ToolFamily, Via, bad_request,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// The type of one request field as a tool list states it: a scalar keeps
/// its type and its enum values; an object, a list or a choice among
/// them is only its bare type. The full schema of each row is
/// `OperationDeclarations::family_schemas`, for a product's explain answer.
fn shallow(schema: &Value, definitions: &Map<String, Value>) -> Value {
    let schema = match schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
    {
        Some(name) => definitions.get(name).unwrap_or(&Value::Null),
        None => schema,
    };
    if let Some(values) = schema.get("enum") {
        return json!({ "enum": values });
    }
    if let Some(value) = schema.get("const") {
        return json!({ "enum": [value] });
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(choices) = schema.get(key).and_then(Value::as_array) {
            let mut kinds: Vec<Value> = vec![];
            for choice in choices {
                let kind = shallow(choice, definitions);
                if kind != json!({"type": "null"}) && !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            return match kinds.len() {
                1 => kinds.pop().expect("one kind"),
                // Choices of plain values are one enum.
                _ if kinds.iter().all(|k| k.get("enum").is_some()) => json!({
                    "enum": kinds
                        .iter()
                        .flat_map(|k| k["enum"].as_array().cloned().unwrap_or_default())
                        .collect::<Vec<_>>()
                }),
                _ => json!({}),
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
        _ if schema.get("properties").is_some() => vec!["object"],
        _ => vec![],
    };
    match types.as_slice() {
        [one] => json!({ "type": one }),
        _ => json!({}),
    }
}

/// One merged field of a family's arguments: each distinct type it has, with
/// the rows that give it that type.
struct MergedField {
    name: String,
    kinds: Vec<(Value, Vec<String>)>,
}

/// The input schema of `tool`: the family's rows' listed request fields
/// merged into one flat `arguments` object, deduplicated by name, each field
/// reduced to its shallow type (step arrays retain their verb enum).
/// `arguments` stays open, so unlisted fields
/// are accepted and each row checks its own at dispatch; `operation` names
/// the row (required for several rows without a declared default); and the request options. A field two rows type differently
/// is a choice of its types, described by the rows that use each. Each row
/// checks its own arguments at dispatch.
pub(crate) fn tool_input(forms: &Forms, tool: &ToolFamily) -> Value {
    let rows = forms.offered_rows(tool);
    let mut fields: Vec<MergedField> = vec![];
    for row in &rows {
        let definitions = row.input_schema["$defs"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (name, property) in row.input_schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if row
                .spec
                .argument(name)
                .is_some_and(|argument| !argument.listed)
                || !forms.offers_argument(row, name, tool)
            {
                continue;
            }
            let kind = forms
                .steps
                .get(&(row.spec.name.clone(), name.clone()))
                .map_or_else(
                    || shallow(property, &definitions),
                    |steps| steps.input_schema(tool.access),
                );
            let index = match fields.iter().position(|field| field.name == *name) {
                Some(index) => index,
                None => {
                    fields.push(MergedField {
                        name: name.clone(),
                        kinds: vec![],
                    });
                    fields.len() - 1
                }
            };
            let kinds = &mut fields[index].kinds;
            match kinds.iter_mut().find(|(existing, _)| *existing == kind) {
                Some((_, users)) => users.push(row.spec.name.clone()),
                None => kinds.push((kind, vec![row.spec.name.clone()])),
            }
        }
    }
    let arguments: Map<String, Value> = fields
        .into_iter()
        .map(|mut field| {
            let schema = if field.kinds.len() == 1 {
                field.kinds.pop().expect("one kind").0
            } else {
                let used_by = field
                    .kinds
                    .iter()
                    .map(|(_, users)| users.join(", "))
                    .collect::<Vec<_>>()
                    .join("; ");
                json!({
                    "anyOf": field.kinds.into_iter().map(|(kind, _)| kind).collect::<Vec<_>>(),
                    "description": format!("typed per operation: {used_by}"),
                })
            };
            (field.name, schema)
        })
        .collect();
    let mut properties = Map::new();
    let mut required = vec![json!("arguments")];
    properties.insert(
        "operation".into(),
        json!({ "enum": rows.iter().map(|r| r.spec.name.clone()).collect::<Vec<_>>() }),
    );
    if rows.len() > 1 && forms.default_operation(tool).is_none() {
        required.insert(0, json!("operation"));
    }
    properties.insert(
        "arguments".into(),
        json!({ "type": "object", "properties": arguments }),
    );
    properties.insert("request_id".into(), json!({"type": "string"}));
    properties.insert(
        "deadline".into(),
        json!({"type": ["integer", "null"], "description": "ms; null: none"}),
    );
    for option in &forms.options {
        let schema = match option {
            RequestOption::BudgetTokens => {
                json!({"type": ["integer", "null"], "description": "tokens; null: unlimited"})
            }
            RequestOption::Cursor => json!({"type": "string"}),
            RequestOption::Fresh => json!({"type": "boolean"}),
            RequestOption::Format => json!({"enum": ["text", "json"]}),
        };
        properties.insert(option.name().into(), schema);
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// A tool's hints. Read-only follows from the read tier and open-world is
/// always stated. Idempotent and destructive mean something only for a tool
/// that writes, and are stated only where they differ from the protocol's
/// defaults for an absent hint (not idempotent, destructive).
fn annotations(tool: &ToolFamily) -> Value {
    let mut hints = Map::new();
    hints.insert("readOnlyHint".into(), (tool.access == Access::Read).into());
    if tool.access != Access::Read {
        if !tool.destructive {
            hints.insert("destructiveHint".into(), false.into());
        }
        if tool.idempotent {
            hints.insert("idempotentHint".into(), true.into());
        }
    }
    hints.insert("openWorldHint".into(), tool.open_world.into());
    Value::Object(hints)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolCall {
    #[serde(default)]
    operation: Option<String>,
    arguments: Value,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    deadline: Deadline,
    #[serde(default)]
    budget_tokens: crate::TokenBudget,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    fresh: bool,
    #[serde(default)]
    format: Format,
}

impl Forms {
    fn tool_name(&self, tool: &str) -> String {
        format!("{}_{tool}", self.product)
    }
    fn tool(&self, name: &str) -> Option<&ToolFamily> {
        self.tools.iter().find(|tool| tool.name == name)
    }
    /// The tool an MCP call names, by its full name.
    fn tool_called(&self, name: &str) -> Option<&ToolFamily> {
        self.tools
            .iter()
            .find(|tool| self.tool_name(&tool.name) == name)
    }
    /// The access a row's home tool grants; none for a row without a tool.
    fn home_access(&self, description: &OperationDescription) -> Option<Access> {
        description
            .spec
            .tool()
            .and_then(|name| self.tool(name))
            .map(|tool| tool.access)
    }
    /// The rows `tool` offers: its own, those of every tool with lower
    /// access, and those of a higher tool whose own access is within this
    /// tool's and that declare arguments needing more (offered without
    /// them), in declaration order. Tools of equal access stay separate
    /// families.
    pub(crate) fn offered_rows(&self, tool: &ToolFamily) -> Vec<&OperationDescription> {
        self.descriptions
            .iter()
            .filter(|d| {
                d.spec.tool() == Some(tool.name.as_str())
                    || self
                        .home_access(d)
                        .is_some_and(|access| access < tool.access)
                    || self.offered_without_some_arguments(d, tool)
            })
            .collect()
    }
    /// `row` belongs to a tool above `tool`, and `tool` offers it without
    /// the arguments that need more than its access.
    fn offered_without_some_arguments(
        &self,
        row: &OperationDescription,
        tool: &ToolFamily,
    ) -> bool {
        self.home_access(row).is_some_and(|home| home > tool.access)
            && row.spec.access <= tool.access
            && self
                .argument_access
                .keys()
                .any(|(operation, _)| *operation == row.spec.name)
    }
    /// Whether `tool` offers `argument` of `row`.
    fn offers_argument(
        &self,
        row: &OperationDescription,
        argument: &str,
        tool: &ToolFamily,
    ) -> bool {
        !self.offered_without_some_arguments(row, tool)
            || self
                .argument_access
                .get(&(row.spec.name.clone(), argument.to_owned()))
                .is_none_or(|declared| declared.access <= tool.access)
    }
    /// The row a call to `tool` runs when it names none: the tool's own
    /// default, else that of the highest tool below it that declares one.
    pub(crate) fn default_operation(&self, tool: &ToolFamily) -> Option<&str> {
        if let Some(own) = self.tool_defaults.get(&tool.name) {
            return Some(own);
        }
        let mut below: Vec<&ToolFamily> = self
            .tools
            .iter()
            .filter(|other| other.access < tool.access)
            .collect();
        below.sort_by_key(|other| std::cmp::Reverse(other.access));
        below
            .into_iter()
            .find_map(|other| self.tool_defaults.get(&other.name).map(String::as_str))
    }
    /// The access `request` needs: its row's, raised by its steps' and by
    /// the arguments it gives.
    fn request_access(&self, request: &RunnableRequest) -> Option<Access> {
        let description = self.description(&request.operation)?;
        let call = self.call_access(&request.operation, &request.arguments);
        Some(description.spec.access.max(call))
    }
    /// The smallest tool that offers `request`'s row and has the access the
    /// request needs.
    fn tool_for(&self, request: &RunnableRequest) -> Option<&ToolFamily> {
        let needed = self.request_access(request)?;
        self.tools
            .iter()
            .filter(|tool| tool.access >= needed)
            .filter(|tool| {
                self.offered_rows(tool)
                    .iter()
                    .any(|row| row.spec.name == request.operation)
            })
            .min_by_key(|tool| tool.access)
    }
    /// The call that runs `request` on the smallest tool that can.
    fn tool_call(&self, request: &RunnableRequest) -> Option<(String, Value)> {
        let tool = &self.tool_for(request)?.clone();
        let several = self.offered_rows(tool).len() > 1;
        let mut call = Map::new();
        call.insert("arguments".into(), request.arguments.clone());
        if several {
            call.insert("operation".into(), request.operation.clone().into());
        }
        call.insert("request_id".into(), request.request_id.clone().into());
        match request.deadline {
            Deadline::Default => {}
            Deadline::None => {
                call.insert("deadline".into(), Value::Null);
            }
            Deadline::Milliseconds(ms) => {
                call.insert("deadline".into(), ms.into());
            }
        }
        match request.budget_tokens {
            crate::TokenBudget::Default => {}
            crate::TokenBudget::Unlimited => {
                call.insert("budget_tokens".into(), Value::Null);
            }
            crate::TokenBudget::Tokens(n) => {
                call.insert("budget_tokens".into(), n.into());
            }
        }
        if let Some(cursor) = &request.cursor {
            call.insert("cursor".into(), cursor.clone().into());
        }
        if request.fresh {
            call.insert("fresh".into(), true.into());
        }
        if request.format == Format::Json {
            call.insert("format".into(), "json".into());
        }
        Some((self.tool_name(&tool.name), Value::Object(call)))
    }
    /// A surface-ready call; absence never falls back to a different surface.
    pub(crate) fn follow_up(&self, via: Via, request: &RunnableRequest) -> Result<String, Failure> {
        if via == Via::Mcp {
            let (name, arguments) = self
                .tool_call(request)
                .ok_or_else(|| bad_request(format!("{} has no MCP surface", request.operation)))?;
            return Ok(format!("{name} {arguments}"));
        }
        self.cli_command(request)
    }
    fn display_follow_up(&self, via: Via, request: &RunnableRequest) -> String {
        self.follow_up(via, request)
            .unwrap_or_else(|error| format!("unavailable: {}", terminal_text(&error.message)))
    }
    /// The one line an answer prints for something it left out.
    pub(crate) fn left_out_line(&self, via: Via, item: &LeftOut) -> String {
        let unit = if item.count == 1 { "entry" } else { "entries" };
        match &item.expand {
            Some(expand) => format!(
                "left out: {} {unit} of {}; read them: {}\n",
                item.count,
                terminal_text(&item.what),
                self.display_follow_up(via, expand)
            ),
            None => format!(
                "left out: {} {unit} of {}\n",
                item.count,
                terminal_text(&item.what)
            ),
        }
    }
    /// The lines after an answer's value: how much was shown, facets,
    /// coverage that is not complete, what was left out, notes and next
    /// steps. Each fact appears once; rows are never repeated here.
    pub(crate) fn footer<T>(
        &self,
        via: Via,
        outcome: &Outcome<T>,
        envelope: &crate::Envelope,
    ) -> String {
        let mut text = String::new();
        if let Some(error) = outcome.failure() {
            match (error.caret(), error.position) {
                (Some(caret), _) => {
                    text.push_str(&terminal_text(caret));
                    text.push('\n');
                }
                (None, Some(span)) => {
                    text.push_str(&format!(
                        "at byte {} ({} bytes)\n",
                        span.offset, span.length
                    ));
                }
                (None, None) => {}
            }
            if let Some(hint) = &error.hint {
                text.push_str(&format!("hint: {}\n", terminal_text(hint)));
            }
            match error.suggestion() {
                Some(Suggestion::Query(query)) => {
                    text.push_str(&format!("did you mean: {}\n", terminal_text(query)));
                }
                Some(Suggestion::Request(request)) => {
                    // A correction already offered as a next call is shown
                    // there once.
                    let shown = self.display_follow_up(via, request);
                    if !envelope
                        .next
                        .iter()
                        .any(|next| self.display_follow_up(via, &next.request) == shown)
                    {
                        text.push_str(&format!("try: {shown}\n"));
                    }
                }
                None => {}
            }
            if !error.candidates().is_empty() {
                text.push_str(&format!(
                    "candidates: {}\n",
                    terminal_text(&error.candidates().join(" · "))
                ));
            }
        }
        if let Outcome::Degraded { missing, .. } = outcome {
            text.push_str(&format!(
                "missing: {}\n",
                terminal_text(&missing.join("; "))
            ));
        }
        if let (Some(count), Some(shown)) = (envelope.count, envelope.shown)
            && (count.value > shown || count.lower_bound)
        {
            let bound = if count.lower_bound { "at least " } else { "" };
            text.push_str(&format!("shown {shown} of {bound}{}\n", count.value));
        }
        for facet in &envelope.facets {
            let counts: Vec<String> = facet
                .counts
                .iter()
                .map(|c| format!("{} {}", terminal_text(&c.value), c.count))
                .collect();
            text.push_str(&format!(
                "by {}: {}\n",
                terminal_text(&facet.field),
                counts.join(" · ")
            ));
        }
        for source in envelope.coverage.iter().filter(|s| !s.is_complete()) {
            let mut words = vec![source.state.state().to_owned()];
            if let Some(why) = source.state.detail() {
                words.push(format!("({why})"));
            }
            for interval in &source.not_complete {
                words.push(format!(
                    "{}–{} {}",
                    interval.start,
                    interval.end,
                    interval.state.state()
                ));
            }
            text.push_str(&format!(
                "coverage: {} {}\n",
                terminal_text(&source.source),
                terminal_text(&words.join(" "))
            ));
        }
        for item in &envelope.left_out {
            text.push_str(&self.left_out_line(via, item));
        }
        for note in &envelope.notes {
            text.push_str(&format!("note: {}\n", terminal_text(note)));
        }
        for next in &envelope.next {
            text.push_str(&format!(
                "next: {}: {}\n",
                terminal_text(&next.label),
                self.display_follow_up(via, &next.request)
            ));
        }
        text
    }
}

impl OperationDeclarations {
    /// Every row of a tool family with its full request schema, for a
    /// product's explain or capabilities answer: the tool list states only
    /// each field's shallow type.
    pub fn family_schemas(&self, family: &str) -> Value {
        Value::Object(
            self.descriptions()
                .iter()
                .filter(|d| d.spec.tool() == Some(family))
                .map(|d| (d.spec.name.clone(), d.input_schema.clone()))
                .collect(),
        )
    }
    /// The schema of an answer (`Answer<Value>`): the envelope every
    /// operation's answer carries. MCP tools carry no output schema; a
    /// product serves this once, from its explain or capabilities answer.
    pub fn answer_schema() -> Value {
        schemars::schema_for!(Answer<Value>).to_value()
    }
    /// The command line that runs `request`, in its row's own argument forms
    /// when they can hold every field, else with `--request JSON`.
    pub fn cli_command(&self, request: &RunnableRequest) -> Result<String, Failure> {
        self.forms().cli_command(request)
    }
    /// The access `request` needs: its row's, raised by its steps' and by
    /// the arguments it gives. None for an undeclared row.
    pub fn request_access(&self, request: &RunnableRequest) -> Option<Access> {
        self.forms().request_access(request)
    }
    /// Structured MCP `tools/call` parameters for the request's declared tool.
    pub fn mcp_call(&self, request: &RunnableRequest) -> Result<Value, Failure> {
        let (name, arguments) = self
            .forms()
            .tool_call(request)
            .ok_or_else(|| bad_request(format!("{} has no MCP surface", request.operation)))?;
        Ok(json!({ "name": name, "arguments": arguments }))
    }
    /// A follow-up as the surface of `via` writes it.
    pub fn follow_up(&self, via: Via, request: &RunnableRequest) -> Result<String, Failure> {
        self.forms().follow_up(via, request)
    }
    /// The MCP `tools/list` entries: one per declared tool that offers a row.
    pub fn mcp_tools(&self) -> Vec<Value> {
        self.tools()
            .iter()
            .filter(|tool| !self.forms().offered_rows(tool).is_empty())
            .map(|tool| {
                json!({
                    "name": self.forms().tool_name(&tool.name),
                    "description": tool.description,
                    "inputSchema": tool_input(self.forms(), tool),
                    "annotations": annotations(tool),
                })
            })
            .collect()
    }
}

impl OperationTable {
    /// The complete MCP JSON-RPC adapter for `tools/list` and `tools/call`,
    /// suitable for stdio or streamable HTTP. The host owns initialization,
    /// authentication and cancellation notifications.
    pub async fn mcp(&self, message: Value, cancellation: CancellationToken) -> Value {
        self.mcp_as(message, Caller::default(), cancellation).await
    }
    pub async fn mcp_as(
        &self,
        message: Value,
        caller: Caller,
        cancellation: CancellationToken,
    ) -> Value {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let result = match message["method"].as_str() {
            Some("tools/list") => Ok(json!({ "tools": self.mcp_tools() })),
            Some("tools/call") => {
                let name = message["params"]["name"].as_str().unwrap_or_default();
                match self.forms().tool_called(name) {
                    Some(_) => {
                        let metadata = message["params"].get("_meta").cloned();
                        let caller = caller.for_mcp_call(metadata.as_ref());
                        Ok(self
                            .tool_result(
                                name,
                                message["params"]["arguments"].clone(),
                                metadata,
                                caller,
                                cancellation,
                            )
                            .await)
                    }
                    None => Err((-32602, "unknown tool")),
                }
            }
            _ => Err((-32601, "method not found")),
        };
        match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        }
    }
    async fn tool_result(
        &self,
        tool: &str,
        arguments: Value,
        metadata: Option<Value>,
        caller: Caller,
        cancellation: CancellationToken,
    ) -> Value {
        let author = caller
            .authorship()
            .map(|a| &a.author)
            .unwrap_or(&crate::Author::UnidentifiedAgent);
        let request = match self.parse_mcp_call_as(tool, arguments.clone(), author) {
            Ok(request) => request,
            Err(failure) => return self.mcp_refusal(&arguments, failure),
        };
        let answer = self
            .call_with(request.clone(), Via::Mcp, caller, metadata, cancellation)
            .await;
        self.mcp_result(Some(&request), answer)
    }
}

/// The fixed sentences of a generated tool description, around the lines
/// generated from the declarations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolText {
    /// What the tool is, ending where its verb lines start.
    pub opening: String,
    /// What follows the operations line; may be empty.
    pub closing: String,
    /// One example call's JSON; may be empty.
    pub example: String,
}

impl OperationDeclarations {
    /// `name(argument, optional?)`: the listed request fields of
    /// `operation` that `tool` offers, optional ones followed by `?`.
    pub fn operation_signature(&self, operation: &str, tool: &str) -> Option<String> {
        let forms = self.forms();
        let row = forms.description(operation)?;
        let tool = forms.tool(tool)?;
        let required = row.input_schema["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let fields: Vec<String> = row.input_schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, _)| name)
            .filter(|name| {
                row.spec
                    .argument(name)
                    .is_none_or(|argument| argument.listed)
            })
            .filter(|name| forms.offers_argument(row, name, tool))
            .map(|name| {
                let optional = !required.contains(&Value::from(name.as_str()));
                format!("{name}{}", if optional { "?" } else { "" })
            })
            .collect();
        Some(format!("{operation}({})", fields.join(", ")))
    }

    /// A tool's description generated from its declarations: the opening,
    /// one line per step verb this tool adds (offered to agents at exactly
    /// its access) with its signature and the first sentence of its help,
    /// the signatures of the rows whose home it is and of a larger tool's
    /// rows it offers without some arguments, the closing and the example.
    /// A smaller tool's verbs and rows are left to that tool's description.
    pub fn tool_description(&self, tool: &str, text: &ToolText) -> Result<String, Failure> {
        let forms = self.forms();
        let family = forms
            .tool(tool)
            .ok_or_else(|| bad_request(format!("unknown tool {tool}")))?;
        let rows = forms.offered_rows(family);
        let mut description = format!("{}\n", text.opening);
        let mut seen: Vec<&str> = vec![];
        for ((operation, _), steps) in &forms.steps {
            if !rows.iter().any(|row| row.spec.name == *operation) {
                continue;
            }
            for verb in steps.verbs() {
                if verb.offered_to_agents()
                    && verb.access() == family.access
                    && !seen.contains(&verb.verb())
                {
                    seen.push(verb.verb());
                    description.push_str(&format!("  {} {}\n", verb.signature(), verb.sentence()));
                }
            }
        }
        let operations: Vec<String> = rows
            .iter()
            .filter(|row| {
                row.spec.tool() == Some(tool) || forms.offered_without_some_arguments(row, family)
            })
            .filter_map(|row| self.operation_signature(&row.spec.name, tool))
            .collect();
        if !operations.is_empty() {
            description.push_str(&format!("Operations: {}\n", operations.join(" | ")));
        }
        if !text.closing.is_empty() {
            description.push_str(&format!("{}\n", text.closing));
        }
        if !text.example.is_empty() {
            description.push_str(&format!("Example: {}", text.example));
        }
        Ok(description.trim_end().to_owned())
    }
}

impl crate::DeclarationsBuilder {
    /// Replace `tool`'s description with the one generated from the rows
    /// and step verbs declared so far ([`OperationDeclarations::tool_description`]).
    /// Call it after declaring them.
    pub fn describe_tool(&mut self, tool: &str, text: &ToolText) -> Result<(), Failure> {
        let description = self.tool_description(tool, text)?;
        std::sync::Arc::make_mut(&mut self.declarations.forms)
            .tools
            .iter_mut()
            .find(|family| family.name == tool)
            .expect("described tool exists")
            .description = description;
        Ok(())
    }
}

/// The prefix of a request ID an MCP proxy derived from the call alone,
/// before the daemon scoped it by the call's computed author.
pub const DERIVED_REQUEST: &str = "mcp-derived:";

impl RunnableRequest {
    /// The request with a proxy-derived ID ([`DERIVED_REQUEST`]) made the
    /// author's: BLAKE3 over the canonical JSON of the author the accepting
    /// transport computed and the derived ID. Only an MCP caller's derived ID
    /// is scoped; any other request is returned unchanged. The ID is BLAKE3
    /// of the author's text form, a NUL byte and the derived ID. Every dispatch
    /// path of `OperationTable` applies it, so products need not.
    pub fn scoped_to(self, caller: &Caller) -> Self {
        let Some(authorship) = caller
            .authorship()
            .filter(|authorship| authorship.via == Via::Mcp)
        else {
            return self;
        };
        let Some(derived) = self.request_id.strip_prefix(DERIVED_REQUEST) else {
            return self;
        };
        // The bytes Polylogue's daemon hashed before this moved here, so a
        // call retried across that change keeps its ID.
        let mut hasher = blake3::Hasher::new();
        hasher.update(authorship.author.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(derived.as_bytes());
        let request_id = hasher.finalize().to_hex().to_string();
        Self { request_id, ..self }
    }
}

impl OperationDeclarations {
    /// Parses an MCP tool's argument envelope into its canonical request.
    /// `name` is the full tool name from `mcp_tools`; its declaration supplies
    /// the operation when the family has one row or declares a default. The row's
    /// typed arguments and the caller's grants remain checked at dispatch.
    pub fn parse_mcp_call(&self, name: &str, arguments: Value) -> Result<RunnableRequest, Failure> {
        self.parse_mcp_call_as(name, arguments, &crate::Author::UnidentifiedAgent)
    }
    /// Parse a call in an MCP server that forwards it to a daemon and cannot
    /// tell its callers apart (one server process serves a session and its
    /// subagents). A call without `request_id` gets an ID derived from the
    /// call alone, marked with [`DERIVED_REQUEST`]; the daemon's dispatch
    /// scopes it by the author it computes for the call
    /// ([`RunnableRequest::scoped_to`]), so two sessions' identical calls are
    /// two requests and one session's retry is a repeat.
    pub fn parse_mcp_proxy_call(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<RunnableRequest, Failure> {
        let derived = arguments.get("request_id").is_none_or(Value::is_null);
        let mut request =
            self.parse_mcp_call_as(name, arguments, &crate::Author::UnidentifiedAgent)?;
        if derived {
            request.request_id = format!("{DERIVED_REQUEST}{}", request.request_id);
        }
        Ok(request)
    }
    /// Parse with the author computed by the accepting transport. The request
    /// cannot supply or override that author.
    pub fn parse_mcp_call_as(
        &self,
        name: &str,
        arguments: Value,
        author: &crate::Author,
    ) -> Result<RunnableRequest, Failure> {
        let tool = self
            .forms()
            .tool_called(name)
            .ok_or_else(|| bad_request(format!("unknown MCP tool {name}")))?;
        let rows: Vec<&str> = self
            .forms()
            .offered_rows(tool)
            .into_iter()
            .map(|description| description.spec.name.as_str())
            .collect();
        let call: ToolCall =
            serde_json::from_value(arguments).map_err(|error| bad_request(error.to_string()))?;
        let operation = match (call.operation.clone(), rows.as_slice()) {
            (Some(operation), _) if rows.contains(&operation.as_str()) => operation,
            (Some(operation), _) => {
                return Err(bad_request(format!(
                    "{operation} is not an operation of this tool ({})",
                    rows.join(", ")
                )));
            }
            (None, [only]) => (*only).to_owned(),
            (None, _) => match self.forms().default_operation(tool) {
                Some(operation) => operation.to_owned(),
                None => {
                    return Err(bad_request(format!(
                        "name the operation: one of {}",
                        rows.join(", ")
                    )));
                }
            },
        };
        // A call's identity is its row's home tool's, as over HTTP, so a
        // retry on a larger tool repeats the same request.
        let home = self
            .forms()
            .description(&operation)
            .and_then(|description| description.spec.tool())
            .map(|home| self.forms().tool_name(home))
            .expect("an offered row belongs to a tool");
        let request = self.request_from_call(call, &home, operation, author)?;
        if let Some(verb) = self
            .forms()
            .person_only_step(&request.operation, &request.arguments)
        {
            return Err(Failure::new(
                FailureKind::Refused,
                format!("{verb} is run by a person, not through a tool"),
            ));
        }
        let needed = self
            .forms()
            .request_access(&request)
            .expect("parsed request names a declared row");
        if needed > tool.access {
            let next = self
                .forms()
                .tool_for(&request)
                .map(|next| self.forms().tool_name(&next.name))
                .unwrap_or_default();
            return Err(Failure::new(
                FailureKind::Refused,
                format!("{} with these arguments needs {next}", request.operation),
            )
            .with_hint(format!("call {next} with the same request"))
            .with_suggestion(Suggestion::Request(request)));
        }
        Ok(request)
    }
    fn request_from_call(
        &self,
        call: ToolCall,
        name: &str,
        operation: String,
        author: &crate::Author,
    ) -> Result<RunnableRequest, Failure> {
        self.validate_steps(&operation, &call.arguments)?;
        let request_id = match call.request_id {
            Some(id) => id,
            None => canonical_json::canonical_hash(
                "command-surface-request",
                &(author.to_string(), name, &operation, &call.arguments),
            )
            .map_err(|error| bad_request(error.to_string()))?
            .to_hex()
            .to_string(),
        };
        let arguments = call.arguments;
        Ok(RunnableRequest {
            operation,
            arguments,
            request_id,
            deadline: call.deadline,
            budget_tokens: call.budget_tokens,
            cursor: call.cursor,
            fresh: call.fresh,
            format: call.format,
        })
    }
    /// Decode an HTTP request with the same identity rule as its MCP tool.
    /// An operation without an MCP surface uses the product name as its tool.
    pub fn parse_http_call(
        &self,
        arguments: Value,
        author: &crate::Author,
    ) -> Result<RunnableRequest, Failure> {
        let call: ToolCall =
            serde_json::from_value(arguments).map_err(|error| bad_request(error.to_string()))?;
        let operation = call
            .operation
            .clone()
            .ok_or_else(|| bad_request("HTTP requests name their operation"))?;
        let description = self.forms().description(&operation).ok_or_else(|| {
            Failure::new(
                crate::FailureKind::NotFound,
                "route does not match operation",
            )
        })?;
        let name = description.spec.tool().map_or_else(
            || self.product().to_owned(),
            |tool| self.forms().tool_name(tool),
        );
        self.request_from_call(call, &name, operation, author)
    }
    /// The MCP `tools/call` result for `answer` to `request` (none when the
    /// call could not be parsed), as [`mcp_tool_result`] sends it: with
    /// `format: text` the declared rendering and footer, with `format: json`
    /// the answer, whose `used_tokens` measures that rendering.
    /// A proxy that forwards the call to its daemon builds its result here too.
    pub fn mcp_result(&self, request: Option<&RunnableRequest>, answer: Answer<Value>) -> Value {
        let format = request.map_or(Format::Text, |request| request.format);
        let RenderedAnswer {
            answer,
            value_text,
            footer,
        } = self.render_answer(Via::Mcp, request, answer, TextStyle::Plain);
        crate::mcp_tool_result(format, format!("{value_text}{footer}"), &answer)
    }
    /// The MCP result of a call refused before it parsed, in the format its
    /// arguments ask for.
    pub fn mcp_refusal(&self, arguments: &Value, failure: Failure) -> Value {
        let format = match arguments.get("format").and_then(Value::as_str) {
            Some("json") => Format::Json,
            _ => Format::Text,
        };
        let RenderedAnswer {
            answer,
            value_text,
            footer,
        } = self.render_answer(Via::Mcp, None, Answer::error(failure), TextStyle::Plain);
        crate::mcp_tool_result(format, format!("{value_text}{footer}"), &answer)
    }
    /// A failure as a program reports it: `failure_line(prefix, …)` and
    /// the shared footer (caret, hint, suggestion, candidates) for `via`.
    pub fn failure_text(&self, prefix: &str, via: Via, failure: &Failure) -> String {
        crate::failure_line(prefix, failure)
            + &self.render_footer(via, &Answer::error(failure.clone()))
    }
    /// The envelope's presentation, without decoding or rendering the response value.
    pub fn render_footer(&self, via: Via, answer: &Answer<Value>) -> String {
        self.forms().footer(via, &answer.outcome, &answer.envelope)
    }
    /// An answer as text for a person or model: the value's rendering
    /// (nothing with `format: json`, whose rows travel as data, or for
    /// `operation` empty) and the envelope's lines, measured after the
    /// envelope is final. Every surface that shows an answer as text calls
    /// this, the command line and MCP here and a product's client for an
    /// answer it read from the socket.
    ///
    /// Budget fitting belongs to the operation while its logical entries are
    /// still typed (`RequestContext::fit`). Rendering preserves those entries
    /// and measures the final text; it never cuts the rendered value again.
    pub fn render_answer(
        &self,
        via: Via,
        request: Option<&RunnableRequest>,
        mut answer: Answer<Value>,
        style: TextStyle,
    ) -> RenderedAnswer {
        let operation = request.map_or("", |request| request.operation.as_str());
        let streamed = self
            .spec_named(operation)
            .is_some_and(|spec| spec.kind == crate::OperationKind::Stream);
        let json = request.is_some_and(|request| request.format == Format::Json);
        let full = match &answer.outcome {
            Outcome::Error(_) => self.render_text("", &answer, style).unwrap_or_default(),
            // With `format: json` what completed travels as data, and the
            // text is the failure alone.
            Outcome::ErrorAfter { .. } if json || streamed || operation.is_empty() => {
                self.render_text("", &answer, style).unwrap_or_default()
            }
            _ if json || streamed || operation.is_empty() => String::new(),
            // A value its renderer refuses is a failed answer on every
            // surface, not a success whose text happens to describe an error.
            _ => match self.render_text(operation, &answer, style) {
                Ok(text) => text,
                Err(failure) => {
                    answer.outcome = Outcome::Error(failure);
                    self.render_text("", &answer, style).unwrap_or_default()
                }
            },
        };
        let value_text = full;
        let footer = self.render_footer(via, &answer);
        let used = approximate_tokens(&format!("{value_text}{footer}"));
        answer.envelope.used_tokens = Some(used);
        RenderedAnswer {
            answer,
            value_text,
            footer,
        }
    }
}

/// Tokens counted one per four bytes, rounded up, the same way everywhere.
fn approximate_tokens(text: &str) -> u32 {
    u32::try_from(text.len().div_ceil(4)).unwrap_or(u32::MAX)
}

/// An answer as an MCP `tools/call` result. Hosts that find a structured
/// part give the model that instead of the text, so each format sends the
/// answer once, in one form: with `format: text` the result is `text` alone,
/// and with `format: json` the answer is `structuredContent` and its compact
/// JSON is the text, so `content` is never empty. `isError` says whether the
/// answer failed. Every product's MCP server builds its result here, whether
/// it renders the text with [`OperationDeclarations::render_answer`] or with
/// its own view of the value.
pub fn mcp_tool_result(format: Format, text: String, answer: &Answer<Value>) -> Value {
    let structured = serde_json::to_value(answer).expect("answers serialize");
    match format {
        Format::Text => json!({
            "isError": answer.is_error(),
            "content": [{"type": "text", "text": text}],
        }),
        Format::Json => json!({
            "isError": answer.is_error(),
            "content": [{"type": "text", "text": structured.to_string()}],
            "structuredContent": structured,
        }),
    }
}
