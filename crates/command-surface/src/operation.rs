//! Typed operations and one dispatch boundary shared by every adapter.
use crate::{
    Answer, Authorship, Deadline, Failure, FailureKind, LatencyClass, Outcome, RunnableRequest,
    Via, bad_request,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    any::{Any, TypeId},
    collections::BTreeMap,
    future::Future,
    ops::ControlFlow,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};

pub type OperationFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Explicit text presentation, supplied by the accepting client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextStyle {
    #[default]
    Plain,
    Ansi,
}

/// Who may call an operation. Each level includes the ones below it.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    Read,
    /// Attributed, reversible writes.
    Write,
    /// Changes that cannot be undone (a tombstone).
    Permanent,
}
impl Access {
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Permanent => "permanent",
        }
    }
}

/// How an operation runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperationKind {
    /// The daemon answers it once. Only a named tool exposes it over MCP.
    Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    /// The daemon sends events until the stream ends or the caller leaves
    /// (a change feed, `follow`). Offered on the CLI, the socket and HTTP
    /// (as server-sent events); not over MCP, whose calls answer once.
    Stream,
    /// Runs in the calling process without the daemon: help, installers,
    /// the MCP server and hook entry points. Command line only.
    Local,
}

/// How one argument is written on the command line. Every surface other
/// than the command line uses the request's field of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArgumentForm {
    /// One word by position, with lists and objects written as JSON.
    /// Required when the request type requires it.
    Positional,
    /// The remaining words by position, flags between them still read as
    /// flags: joined by spaces for a string field, a list for an array field.
    Words,
    /// Everything after it, flags included, the same way.
    Rest,
    /// `--name VALUE`.
    Named,
    /// `--name VALUE`, repeatable; the values form a list.
    Repeated,
    /// `--name` alone, for a boolean field.
    Flag,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArgumentSpec {
    /// The request field (`request_id` style); `--request-id` on the command line.
    pub name: String,
    pub form: ArgumentForm,
    pub help: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<char>,
    /// Acts on the calling machine (`--out FILE`): read by the command line
    /// and kept out of the request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub calling_process: bool,
    /// Split one repeated CLI value into several textual items. HTTP pairs
    /// and canonical JSON retain their own value representation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_delimiter: Option<char>,
    /// Named in the MCP tool list. An unlisted field is still accepted and
    /// checked by its row at dispatch; a product's explain answer lists it
    /// (`OperationDeclarations::family_schemas`).
    #[serde(default = "listed", skip_serializing_if = "is_listed")]
    pub listed: bool,
}
impl ArgumentSpec {
    pub fn new(name: impl Into<String>, form: ArgumentForm, help: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            form,
            help: help.into(),
            short: None,
            calling_process: false,
            value_delimiter: None,
            listed: true,
        }
    }
    /// Leave the field out of the MCP tool list; it stays accepted.
    pub fn unlisted(mut self) -> Self {
        self.listed = false;
        self
    }
    pub fn delimiter(mut self, delimiter: char) -> Self {
        self.value_delimiter = Some(delimiter);
        self
    }
    pub fn short(mut self, short: char) -> Self {
        self.short = Some(short);
        self
    }
    pub fn calling_process(mut self) -> Self {
        self.calling_process = true;
        self
    }
    pub(crate) fn flag(&self) -> String {
        format!("--{}", self.name.replace('_', "-"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OperationSpec {
    pub name: String,
    /// Empty when the row has no command-line surface.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    pub summary: String,
    /// Why this operation cannot be a query plus an existing operation.
    pub reason: String,
    #[serde(flatten)]
    pub kind: OperationKind,
    /// Its own HTTP route; none for a local operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_route: Option<String>,
    pub latency: LatencyClass,
    pub failures: Vec<FailureKind>,
    pub access: Access,
    /// How each request field is written on the command line. A field with
    /// no entry is written `--name VALUE`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<ArgumentSpec>,
    /// Shown in help; a row that programs run and people do not is not.
    #[serde(default = "listed")]
    pub listed: bool,
}
fn listed() -> bool {
    true
}
fn is_listed(listed: &bool) -> bool {
    *listed
}
impl OperationSpec {
    /// A request row of `tool`, readable by anyone, with no declared arguments.
    pub fn request(
        name: impl Into<String>,
        command: &[&str],
        tool: impl Into<String>,
        summary: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let command: Vec<String> = command.iter().map(|word| (*word).to_owned()).collect();
        Self {
            http_route: (!command.is_empty()).then(|| format!("/v1/{}", command.join("/"))),
            name: name.into(),
            command,
            summary: summary.into(),
            reason: reason.into(),
            kind: OperationKind::Request {
                tool: Some(tool.into()),
            },
            latency: LatencyClass::Read,
            failures: vec![],
            access: Access::Read,
            arguments: vec![],
            listed: true,
        }
    }
    pub fn tool(&self) -> Option<&str> {
        match &self.kind {
            OperationKind::Request { tool } => tool.as_deref(),
            _ => None,
        }
    }
    pub fn argument(&self, name: &str) -> Option<&ArgumentSpec> {
        self.arguments.iter().find(|argument| argument.name == name)
    }
}

/// One MCP tool: an access tier. It holds its own request rows, offers
/// every row of a tool with lower access as well, and offers the step verbs
/// at or below its access; a call that needs more is refused with the tool
/// that can run it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolFamily {
    /// `query`; the tool is `<product>_query`.
    pub name: String,
    /// The most a call to this tool may do. Its own rows need no more.
    pub access: Access,
    /// Sent to the model verbatim.
    pub description: String,
    /// Its rows reach beyond the product (another session, a web chat).
    #[serde(default)]
    pub open_world: bool,
    /// A retried call with the same `request_id` is applied once. A family
    /// whose rows start a new action on every call says no.
    pub idempotent: bool,
    /// A call may delete or overwrite what is there. Additive acts, even
    /// ones that cannot be taken back, are not destructive.
    pub destructive: bool,
}

/// One request row. Its response type supplies every surface, including
/// terminal text.
///
/// The returned future owns its work. Drop cancels it, and blocking workers
/// must check the context token at least every 100 ms. Do not spawn unowned
/// work. A write stores request identity and its result atomically with its
/// mutation in the product's transaction, so a retry, concurrent or after a
/// restart, is applied once.
pub trait Operation: Send + Sync + 'static {
    type Request: Serialize + DeserializeOwned + JsonSchema + Send + 'static;
    type Response: Serialize + DeserializeOwned + JsonSchema + Send + 'static;
    /// Access for this typed request. The declaration advertises the row's maximum.
    fn required_access(
        &self,
        _request: &Self::Request,
        declared: Access,
        _caller: &Caller,
    ) -> Access {
        declared
    }
    /// Recognize native failure codes returned by this operation's external engine.
    /// Registered product codes still require their registered kind, and the
    /// operation must declare the failure kind. Other operations do not inherit this.
    fn accepts_native_failure_code(&self, _code: &str, _kind: FailureKind) -> bool {
        false
    }
    /// Whether this typed request has a cancellable read phase.
    fn has_read_phase(&self, _request: &Self::Request) -> bool {
        true
    }
    /// Default read deadline for this typed request. Explicit request deadlines
    /// still override this default; `None` leaves only caller cancellation.
    fn default_read_deadline(
        &self,
        _request: &Self::Request,
        declared: Option<Duration>,
    ) -> Option<Duration> {
        declared
    }
    fn execute(
        &self,
        request: Self::Request,
        context: RequestContext,
    ) -> OperationFuture<'_, Answer<Self::Response>>;
}

/// Typed stream items include late failures as well as successful events.
pub type EventReceiver<E> = tokio::sync::mpsc::Receiver<Result<E, Failure>>;

/// One stream row: opening it yields its events until the sender closes.
pub trait StreamOperation: Send + Sync + 'static {
    type Request: Serialize + DeserializeOwned + JsonSchema + Send + 'static;
    type Event: Serialize + DeserializeOwned + JsonSchema + Send + 'static;
    fn open(
        &self,
        request: Self::Request,
        context: RequestContext,
    ) -> OperationFuture<'_, Result<EventReceiver<Self::Event>, Failure>>;
}

/// One request row with both a bounded answer and a typed event delivery.
pub trait TransferOperation:
    Operation + StreamOperation<Request = <Self as Operation>::Request>
{
    fn streaming(&self, request: &<Self as Operation>::Request) -> bool;
}

/// A stream's typed failures end delivery without a successful terminal answer.
pub struct Events {
    events: Option<Box<dyn ErasedEvents>>,
    context: RequestContext,
    declarations: Arc<OperationDeclarations>,
    done: bool,
    _guard: DropGuard,
}
impl Events {
    pub async fn next(&mut self) -> Option<Result<Value, Failure>> {
        if self.done {
            return None;
        }
        let event = tokio::select! {
            biased;
            failure = self.context.wait_for_read_stop() => Some(Err(failure)),
            event = self.events.as_mut().expect("active stream has a receiver").receive() => event,
        };
        if event.as_ref().is_none_or(Result::is_err) {
            self.done = true;
            self.events = None;
            self.context.cancellation.cancel();
        }
        event.map(|value| {
            value.map_err(|error| {
                let spec = self
                    .declarations
                    .spec_named(&self.context.request().operation)
                    .expect("bound stream is declared");
                self.declarations.checked_failure(error, spec, false)
            })
        })
    }
}
trait ErasedEvents: Send {
    fn receive(&mut self) -> OperationFuture<'_, Option<Result<Value, Failure>>>;
}
impl<T: Serialize + Send + 'static> ErasedEvents for EventReceiver<T> {
    fn receive(&mut self) -> OperationFuture<'_, Option<Result<Value, Failure>>> {
        Box::pin(async move {
            self.recv().await.map(|event| {
                event.and_then(|event| {
                    serde_json::to_value(event)
                        .map_err(|error| Failure::new(FailureKind::Io, error.to_string()))
                })
            })
        })
    }
}

enum Phase {
    Reading,
    OwnedWrite,
    Stopped(Failure),
}
struct ReadLifetime {
    phase: Phase,
    deadline: Option<Instant>,
    parent: CancellationToken,
}

#[derive(Clone)]
pub struct RequestContext {
    /// How the request arrived, set by the transport that accepted it; a
    /// caller cannot set this in JSON. Follow-ups are written for it: an MCP
    /// tool call for `mcp`, a command line otherwise.
    pub via: Via,
    pub request_id: String,
    pub cancellation: CancellationToken,
    caller: Caller,
    request: Arc<RunnableRequest>,
    lifetime: Arc<Mutex<ReadLifetime>>,
    cursor: Option<String>,
    fresh: bool,
    format: crate::Format,
    /// An MCP call's own `_meta`, where a harness puts per-call identity.
    metadata: Option<Value>,
    forms: Arc<Forms>,
    progress: Arc<Mutex<Progress>>,
}
/// Trusted product identity, supplied after authentication or peer inspection.
/// It is never deserialized from a request. Scope namespaces retry identities.
#[derive(Clone)]
pub struct Caller {
    scope: String,
    identity: Option<Arc<dyn Any + Send + Sync>>,
    authorship: Option<Authorship>,
    evidence: Option<crate::CallerEvidence>,
    access: Access,
}
impl Default for Caller {
    fn default() -> Self {
        Self {
            scope: String::new(),
            identity: None,
            authorship: None,
            evidence: None,
            access: Access::Read,
        }
    }
}
impl Caller {
    pub fn authenticated<T: Any + Send + Sync>(scope: impl Into<String>, identity: T) -> Self {
        Self {
            scope: scope.into(),
            identity: Some(Arc::new(identity)),
            ..Self::default()
        }
    }
    /// The computed author, echoed in every answer's envelope.
    pub fn with_authorship(mut self, authorship: Authorship) -> Self {
        self.authorship = Some(authorship);
        self
    }
    /// What the transport observed about the caller. An MCP call through
    /// `mcp_as` (stdio, or an MCP frame on the socket) computes its author
    /// from this and the call's own `_meta`, the same way on every path.
    pub fn with_evidence(mut self, evidence: crate::CallerEvidence) -> Self {
        self.evidence = Some(evidence);
        self
    }
    pub fn evidence(&self) -> Option<&crate::CallerEvidence> {
        self.evidence.as_ref()
    }
    /// The caller of one MCP call: with evidence, its author is computed by
    /// `author_of` over that evidence and the session the call names in
    /// `_meta.session` (`harness:native`). Without evidence the server's
    /// authorship stands.
    pub(crate) fn for_mcp_call(&self, metadata: Option<&Value>) -> Self {
        let mut caller = self.clone();
        if let Some(evidence) = &self.evidence {
            let mut evidence = evidence.clone();
            evidence.call_session = metadata
                .and_then(|meta| meta.get("session"))
                .and_then(Value::as_str)
                .and_then(crate::AgentSession::parse);
            caller.authorship = Some(crate::author_of(&evidence, Via::Mcp, None));
            caller.evidence = Some(evidence);
        }
        caller
    }
    /// The highest access the caller's credential grants. A caller grants
    /// read access until the server says more.
    pub fn with_access(mut self, access: Access) -> Self {
        self.access = access;
        self
    }
    pub fn identity<T: Any>(&self) -> Option<&T> {
        self.identity.as_ref()?.downcast_ref()
    }
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn authorship(&self) -> Option<&Authorship> {
        self.authorship.as_ref()
    }
    pub fn access(&self) -> Access {
        self.access
    }
}

#[derive(Clone, Debug, Default)]
struct Progress {
    stage: String,
    rows_scanned: Option<u64>,
    narrower: Option<RunnableRequest>,
}
impl RequestContext {
    /// The exact accepted envelope, including its original argument object.
    pub fn request(&self) -> &RunnableRequest {
        &self.request
    }
    pub fn read_deadline(&self) -> Option<Instant> {
        self.lifetime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .deadline
    }
    /// Atomically win ownership before handing a mutation to its writer.
    pub fn finish_read_phase(&self) -> Result<(), Failure> {
        self.read_state(true)
    }
    fn read_state(&self, finish: bool) -> Result<(), Failure> {
        let mut lifetime = self
            .lifetime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match &lifetime.phase {
            Phase::OwnedWrite => return Ok(()),
            Phase::Stopped(failure) => return Err(failure.clone()),
            Phase::Reading => {}
        }
        let failure = if lifetime.parent.is_cancelled() || self.cancellation.is_cancelled() {
            Some(Failure::new(FailureKind::Cancelled, "request cancelled"))
        } else if lifetime
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some(timeout_failure(&self.request.operation, &self.progress))
        } else {
            None
        };
        if let Some(failure) = failure {
            lifetime.phase = Phase::Stopped(failure.clone());
            self.cancellation.cancel();
            return Err(failure);
        }
        if finish {
            lifetime.phase = Phase::OwnedWrite;
        }
        Ok(())
    }
    async fn wait_for_read_stop(&self) -> Failure {
        let (parent, deadline) = {
            let lifetime = self
                .lifetime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            (lifetime.parent.clone(), lifetime.deadline)
        };
        tokio::select! {
            biased;
            _ = parent.cancelled() => {},
            _ = self.cancellation.cancelled() => {},
            _ = async { match deadline { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => {},
        }
        match self.read_state(false) {
            Err(failure) => failure,
            Ok(()) => std::future::pending().await,
        }
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }
    pub fn metadata(&self) -> Option<&Value> {
        self.metadata.as_ref()
    }
    /// The cursor the request continues from.
    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }
    /// Whether the caller asked to see in full what it already holds.
    pub fn fresh(&self) -> bool {
        self.fresh
    }
    pub fn format(&self) -> crate::Format {
        self.format
    }
    /// How this request's surface writes a follow-up: a command line, or an
    /// MCP tool call.
    pub fn follow_up(&self, request: &RunnableRequest) -> Result<String, Failure> {
        self.forms.follow_up(self.via, request)
    }
    /// Called between bounded work units. Also supplies the timeout diagnostic.
    pub fn progress(
        &self,
        stage: impl Into<String>,
        rows_scanned: u64,
        narrower: Option<RunnableRequest>,
    ) -> Result<(), Failure> {
        self.set_progress(stage, Some(rows_scanned), narrower)
    }
    fn set_progress(
        &self,
        stage: impl Into<String>,
        rows_scanned: Option<u64>,
        narrower: Option<RunnableRequest>,
    ) -> Result<(), Failure> {
        *self.progress.lock().unwrap_or_else(|e| e.into_inner()) = Progress {
            stage: stage.into(),
            rows_scanned,
            narrower,
        };
        self.check_cancelled()
    }
    pub(crate) fn check_cancelled(&self) -> Result<(), Failure> {
        self.read_state(false)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationDescription {
    #[serde(flatten)]
    pub spec: OperationSpec,
    /// The CLI supplies the whole typed argument object on standard input.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cli_stdin: bool,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    /// The answer's schema; for a stream, one event's.
    #[serde(rename = "outputSchema")]
    pub output_schema: Value,
    /// A request row may also expose finite typed event delivery.
    #[serde(
        rename = "eventSchema",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub event_schema: Option<Value>,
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

enum Row {
    Request(Box<dyn ErasedOperation>),
    Stream(Box<dyn ErasedStream>),
    Local,
}

struct Policy {
    access: Access,
    read_phase: bool,
    default_read_deadline: Option<Duration>,
}

type RunRequest<'a, T> = Box<dyn FnOnce(RequestContext) -> OperationFuture<'a, T> + Send + 'a>;

struct PreparedAnswer<'a> {
    policy: Policy,
    run: Option<RunRequest<'a, Answer<Value>>>,
}

type OpenEvents<'a> = RunRequest<'a, Result<Box<dyn ErasedEvents>, Failure>>;

enum RequestArguments<'a> {
    Wire(&'a Value),
    Decoded(Box<dyn Any + Send>),
}

impl RequestArguments<'_> {
    fn decode<T: DeserializeOwned + Send + 'static>(self) -> Result<T, Failure> {
        match self {
            Self::Wire(arguments) => decode_request(arguments),
            // The downcast failure returns the request itself. Never print caller data.
            Self::Decoded(arguments) => {
                let Ok(arguments) = arguments.downcast::<T>() else {
                    return Err(Failure::new(
                        FailureKind::Io,
                        "operation argument type mismatch",
                    ));
                };
                Ok(*arguments)
            }
        }
    }
}

trait ErasedOperation: Send + Sync {
    fn accepts_native_failure_code(&self, code: &str, kind: FailureKind) -> bool;
    fn request_type(&self) -> TypeId;

    fn prepare_answer(
        &self,
        arguments: RequestArguments<'_>,
        declared: Access,
        default_read_deadline: Option<Duration>,
        caller: &Caller,
    ) -> Result<PreparedAnswer<'_>, Failure>;
    fn streaming(&self, arguments: &Value) -> Result<bool, Failure>;
    fn prepare_stream(
        &self,
        _arguments: &Value,
        _declared: Access,
        _default_read_deadline: Option<Duration>,
        _caller: &Caller,
    ) -> Result<Option<(Policy, OpenEvents<'_>)>, Failure> {
        Ok(None)
    }
}
struct RequestHandler<O>(O);
struct TransferHandler<O>(O);

fn decode_request<T: DeserializeOwned>(arguments: &Value) -> Result<T, Failure> {
    serde_json::from_value(arguments.clone()).map_err(|error| bad_request(error.to_string()))
}

fn policy<O: Operation>(
    operation: &O,
    request: &O::Request,
    declared: Access,
    default_read_deadline: Option<Duration>,
    caller: &Caller,
) -> Policy {
    Policy {
        access: operation.required_access(request, declared, caller),
        read_phase: operation.has_read_phase(request),
        default_read_deadline: operation.default_read_deadline(request, default_read_deadline),
    }
}
fn answer_request<O: Operation>(
    operation: &O,
    request: O::Request,
    context: RequestContext,
) -> OperationFuture<'_, Answer<Value>> {
    Box::pin(async move {
        let answer = Operation::execute(operation, request, context).await;
        let Answer { outcome, envelope } = answer;
        let outcome = match outcome.map(serde_json::to_value) {
            Outcome::Ok(Ok(value)) => Outcome::Ok(value),
            Outcome::Empty(Ok(value)) => Outcome::Empty(value),
            Outcome::Degraded {
                value: Ok(value),
                missing,
            } => Outcome::Degraded { value, missing },
            Outcome::Error(error) => Outcome::Error(error),
            Outcome::ErrorAfter {
                value: Ok(value),
                error,
            } => Outcome::ErrorAfter { value, error },
            Outcome::Ok(Err(error))
            | Outcome::Empty(Err(error))
            | Outcome::Degraded {
                value: Err(error), ..
            }
            | Outcome::ErrorAfter {
                value: Err(error), ..
            } => Outcome::Error(Failure::new(FailureKind::Io, error.to_string())),
        };
        Answer { outcome, envelope }
    })
}
impl<O: Operation> ErasedOperation for RequestHandler<O> {
    fn accepts_native_failure_code(&self, code: &str, kind: FailureKind) -> bool {
        self.0.accepts_native_failure_code(code, kind)
    }

    fn request_type(&self) -> TypeId {
        TypeId::of::<O::Request>()
    }

    fn prepare_answer(
        &self,
        arguments: RequestArguments<'_>,
        declared: Access,
        default_read_deadline: Option<Duration>,
        caller: &Caller,
    ) -> Result<PreparedAnswer<'_>, Failure> {
        let request = arguments.decode()?;
        let policy = policy(&self.0, &request, declared, default_read_deadline, caller);
        Ok(PreparedAnswer {
            policy,
            run: Some(Box::new(move |context| {
                answer_request(&self.0, request, context)
            })),
        })
    }
    fn streaming(&self, _arguments: &Value) -> Result<bool, Failure> {
        Ok(false)
    }
}
impl<O: TransferOperation> ErasedOperation for TransferHandler<O> {
    fn accepts_native_failure_code(&self, code: &str, kind: FailureKind) -> bool {
        self.0.accepts_native_failure_code(code, kind)
    }

    fn request_type(&self) -> TypeId {
        TypeId::of::<<O as Operation>::Request>()
    }

    fn prepare_answer(
        &self,
        arguments: RequestArguments<'_>,
        declared: Access,
        default_read_deadline: Option<Duration>,
        caller: &Caller,
    ) -> Result<PreparedAnswer<'_>, Failure> {
        let request = arguments.decode()?;
        let policy = policy(&self.0, &request, declared, default_read_deadline, caller);
        let run: Option<RunRequest<'_, Answer<Value>>> =
            if TransferOperation::streaming(&self.0, &request) {
                None
            } else {
                Some(Box::new(move |context| {
                    answer_request(&self.0, request, context)
                }))
            };
        Ok(PreparedAnswer { policy, run })
    }
    fn streaming(&self, arguments: &Value) -> Result<bool, Failure> {
        let request = decode_request(arguments)?;
        Ok(TransferOperation::streaming(&self.0, &request))
    }
    fn prepare_stream(
        &self,
        arguments: &Value,
        declared: Access,
        default_read_deadline: Option<Duration>,
        caller: &Caller,
    ) -> Result<Option<(Policy, OpenEvents<'_>)>, Failure> {
        let request = decode_request(arguments)?;
        if !TransferOperation::streaming(&self.0, &request) {
            return Ok(None);
        }
        let policy = policy(&self.0, &request, declared, default_read_deadline, caller);
        Ok(Some((
            policy,
            Box::new(move |context| Box::pin(open_events(&self.0, request, context))),
        )))
    }
}
trait ErasedStream: Send + Sync {
    fn open(
        &self,
        arguments: Value,
        context: RequestContext,
    ) -> OperationFuture<'_, Result<Box<dyn ErasedEvents>, Failure>>;
}
async fn open_events<S: StreamOperation>(
    stream: &S,
    request: S::Request,
    context: RequestContext,
) -> Result<Box<dyn ErasedEvents>, Failure> {
    let receiver = stream.open(request, context).await?;
    Ok(Box::new(receiver))
}
impl<S: StreamOperation> ErasedStream for S {
    fn open(
        &self,
        arguments: Value,
        context: RequestContext,
    ) -> OperationFuture<'_, Result<Box<dyn ErasedEvents>, Failure>> {
        Box::pin(async move {
            let request = serde_json::from_value(arguments)
                .map_err(|error| bad_request(error.to_string()))?;
            open_events(self, request, context).await
        })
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
    renderers: Vec<Presentation>,
    deadlines: Deadlines,
    failure_codes: BTreeMap<String, FailureKind>,
    default_operation: Option<DefaultOperation>,
}
struct DefaultOperation {
    name: String,
    accepts_first: fn(&str) -> bool,
}
type Renderer =
    Box<dyn Fn(Value, Option<TextStyle>) -> Result<Option<String>, Failure> + Send + Sync>;
#[derive(Default)]
struct Presentation {
    answer: Option<Renderer>,
    event: Option<Renderer>,
}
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
                failure_codes: BTreeMap::from([(
                    crate::DEADLINE_EXCEEDED.to_owned(),
                    FailureKind::Timeout,
                )]),
                default_operation: None,
            },
        }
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
    pub(crate) fn default_operation(&self) -> Option<&OperationDescription> {
        self.default_operation
            .as_ref()
            .and_then(|operation| self.forms.description(&operation.name))
    }
    pub(crate) fn accepts_default_first(&self, word: &str) -> bool {
        self.default_operation
            .as_ref()
            .is_some_and(|operation| (operation.accepts_first)(word))
    }
    fn index(&self, name: &str) -> Option<usize> {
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
    pub fn render_event(
        &self,
        operation: &str,
        event: Value,
        style: TextStyle,
    ) -> Result<String, Failure> {
        let index = self
            .index(operation)
            .ok_or_else(|| bad_request(format!("{operation} is not a stream")))?;
        if self.descriptions()[index].spec.kind != OperationKind::Stream
            && self.descriptions()[index].event_schema.is_none()
        {
            return Err(bad_request(format!("{operation} is not a stream")));
        }
        self.renderers[index]
            .event
            .as_ref()
            .expect("stream declaration has a renderer")(event, Some(style))
        .map(|text| text.expect("text style requests rendering"))
    }
    fn answer_renderer(&self, operation: &str) -> Result<&Renderer, Failure> {
        let index = self
            .index(operation)
            .ok_or_else(|| bad_request(format!("{operation} has no answer to render")))?;
        if !matches!(
            self.descriptions()[index].spec.kind,
            OperationKind::Request { .. }
        ) {
            return Err(bad_request(format!("{operation} has no answer to render")));
        }
        Ok(self.renderers[index]
            .answer
            .as_ref()
            .expect("request declaration has a renderer"))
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
    fn checked_failure(&self, error: Failure, spec: &OperationSpec, native: bool) -> Failure {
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
    /// The row a command line runs when its first words name no command
    /// (`polylogue QUERY`). The product predicate checks the first lexical
    /// operand before positional words are joined. Empty input and explicit
    /// structured `--request` input have no first operand to check.
    pub fn set_default_operation(
        &mut self,
        name: impl Into<String>,
        accepts_first: fn(&str) -> bool,
    ) -> Result<(), Failure> {
        let name = name.into();
        let spec = self
            .spec_named(&name)
            .ok_or_else(|| bad_request(format!("unknown operation {name}")))?;
        if matches!(spec.kind, OperationKind::Stream) {
            return Err(bad_request("a stream cannot be the default operation"));
        }
        if spec.command.is_empty() {
            return Err(bad_request(
                "the default operation needs a command-line surface",
            ));
        }
        self.declarations.default_operation = Some(DefaultOperation {
            name,
            accepts_first,
        });
        Ok(())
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
                event_schema: None,
            },
            Presentation {
                answer: Some(renderer(render)),
                event: None,
            },
        )
    }
    pub fn declare_stream<A: JsonSchema, E: Serialize + DeserializeOwned + JsonSchema + 'static>(
        &mut self,
        spec: OperationSpec,
        render: fn(&E, TextStyle) -> String,
    ) -> Result<(), Failure> {
        if spec.kind != OperationKind::Stream {
            return Err(bad_request("stream declaration needs a stream kind"));
        }
        self.add(
            OperationDescription {
                spec,
                cli_stdin: false,
                input_schema: schema_for!(A).to_value(),
                output_schema: schema_for!(E).to_value(),
                event_schema: None,
            },
            Presentation {
                answer: None,
                event: Some(renderer(render)),
            },
        )
    }
    pub fn declare_transfer<
        A: JsonSchema,
        R: Serialize + DeserializeOwned + JsonSchema + 'static,
        E: Serialize + DeserializeOwned + JsonSchema + 'static,
    >(
        &mut self,
        spec: OperationSpec,
        answer: fn(&R, TextStyle) -> String,
        event: fn(&E, TextStyle) -> String,
    ) -> Result<(), Failure> {
        if !matches!(spec.kind, OperationKind::Request { .. }) {
            return Err(bad_request("transfer declaration needs a request kind"));
        }
        self.add(
            OperationDescription {
                spec,
                cli_stdin: false,
                input_schema: schema_for!(A).to_value(),
                output_schema: schema_for!(Answer<R>).to_value(),
                event_schema: Some(schema_for!(E).to_value()),
            },
            Presentation {
                answer: Some(renderer(answer)),
                event: Some(renderer(event)),
            },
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
                event_schema: None,
            },
            Presentation::default(),
        )
    }
    fn add(
        &mut self,
        description: OperationDescription,
        renderer: Presentation,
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

/// Real runtime handlers bound to one immutable declaration owner.
pub struct OperationTable {
    declarations: Arc<OperationDeclarations>,
    rows: Vec<Option<Row>>,
}
impl std::ops::Deref for OperationTable {
    type Target = OperationDeclarations;
    fn deref(&self) -> &Self::Target {
        &self.declarations
    }
}
impl OperationTable {
    pub fn new(declarations: Arc<OperationDeclarations>) -> Self {
        let rows = declarations
            .descriptions()
            .iter()
            .map(|d| {
                if d.spec.kind == OperationKind::Local {
                    Some(Row::Local)
                } else {
                    None
                }
            })
            .collect();
        Self { declarations, rows }
    }
    pub fn declarations(&self) -> &Arc<OperationDeclarations> {
        &self.declarations
    }
    /// Declared operations that have no handler yet, in declaration order.
    /// Local rows run in the calling process and need none.
    pub fn unbound(&self) -> Vec<&str> {
        self.declarations
            .descriptions()
            .iter()
            .zip(&self.rows)
            .filter(|(_, row)| row.is_none())
            .map(|(description, _)| description.spec.name.as_str())
            .collect()
    }
    /// Refuse a table with an operation declared but never bound. A product
    /// checks once its bindings are done, so a missing handler fails at
    /// startup rather than on the first call to it.
    pub fn check_bound(&self) -> Result<(), Failure> {
        let unbound = self.unbound();
        if unbound.is_empty() {
            return Ok(());
        }
        Err(Failure::new(
            FailureKind::NotConfigured,
            format!(
                "declared operations have no handler: {}",
                unbound.join(", ")
            ),
        ))
    }
    pub fn bind<O: Operation>(&mut self, name: &str, operation: O) -> Result<(), Failure> {
        let index = self.binding(
            name,
            schema_for!(O::Request).to_value(),
            schema_for!(Answer<O::Response>).to_value(),
            true,
            None,
        )?;
        self.rows[index] = Some(Row::Request(Box::new(RequestHandler(operation))));
        Ok(())
    }
    pub fn bind_stream<S: StreamOperation>(
        &mut self,
        name: &str,
        stream: S,
    ) -> Result<(), Failure> {
        let index = self.binding(
            name,
            schema_for!(S::Request).to_value(),
            schema_for!(S::Event).to_value(),
            false,
            None,
        )?;
        self.rows[index] = Some(Row::Stream(Box::new(stream)));
        Ok(())
    }
    pub fn bind_transfer<O: TransferOperation>(
        &mut self,
        name: &str,
        operation: O,
    ) -> Result<(), Failure> {
        let index = self.binding(
            name,
            schema_for!(<O as Operation>::Request).to_value(),
            schema_for!(Answer<O::Response>).to_value(),
            true,
            Some(schema_for!(O::Event).to_value()),
        )?;
        self.rows[index] = Some(Row::Request(Box::new(TransferHandler(operation))));
        Ok(())
    }
    /// Decide event delivery from the checked request type, never JSON field names.
    pub fn streaming(&self, request: &RunnableRequest) -> Result<bool, Failure> {
        let (_, row) = self.row(&request.operation).ok_or_else(|| {
            bad_request(format!(
                "unknown or unbound operation {}",
                request.operation
            ))
        })?;
        match row {
            Row::Request(operation) => operation.streaming(&request.arguments),
            Row::Stream(_) => Ok(true),
            Row::Local => Ok(false),
        }
    }
    fn binding(
        &self,
        name: &str,
        input: Value,
        output: Value,
        request: bool,
        event_schema: Option<Value>,
    ) -> Result<usize, Failure> {
        let index = self
            .declarations
            .index(name)
            .ok_or_else(|| bad_request(format!("unknown operation {name}")))?;
        let description = &self.declarations.descriptions()[index];
        let kind_matches = if request {
            matches!(description.spec.kind, OperationKind::Request { .. })
        } else {
            description.spec.kind == OperationKind::Stream
        };
        if !kind_matches
            || description.input_schema != input
            || description.output_schema != output
            || description.event_schema != event_schema
        {
            return Err(bad_request(format!(
                "binding {name} does not match its declared kind and schemas"
            )));
        }
        if self.rows[index].is_some() {
            return Err(bad_request(format!("operation {name} is already bound")));
        }
        Ok(index)
    }
    fn row(&self, name: &str) -> Option<(&OperationDescription, &Row)> {
        let index = self.declarations.index(name)?;
        Some((
            &self.declarations.descriptions()[index],
            self.rows[index].as_ref()?,
        ))
    }
    pub async fn call(
        &self,
        request: RunnableRequest,
        via: Via,
        cancellation: CancellationToken,
    ) -> Answer<Value> {
        self.call_as(request, via, Caller::default(), cancellation)
            .await
    }
    pub async fn call_as(
        &self,
        request: RunnableRequest,
        via: Via,
        caller: Caller,
        cancellation: CancellationToken,
    ) -> Answer<Value> {
        self.call_with(request, via, caller, None, cancellation)
            .await
    }

    /// Let an authenticated native transport inspect the same typed arguments
    /// used for finite execution. `Break` serves the request in the transport;
    /// `Continue` supplies its caller and effective deadline to normal dispatch.
    /// The hook can inspect the original envelope and cannot replace its arguments.
    pub async fn call_with_admission<A: DeserializeOwned + Send + 'static, B>(
        &self,
        mut request: RunnableRequest,
        via: Via,
        cancellation: CancellationToken,
        admit: impl FnOnce(&A, &RunnableRequest) -> ControlFlow<B, (Caller, Deadline)>,
    ) -> Result<ControlFlow<B, Answer<Value>>, serde_json::Error> {
        let Some((_, Row::Request(operation))) = self.row(&request.operation) else {
            return Ok(ControlFlow::Continue(Answer::error(bad_request(
                "native admission requires a bound request operation",
            ))));
        };
        if operation.request_type() != TypeId::of::<A>() {
            return Ok(ControlFlow::Continue(Answer::error(Failure::new(
                FailureKind::Io,
                "operation argument type mismatch",
            ))));
        }
        let arguments = A::deserialize(&request.arguments)?;
        let (caller, deadline) = match admit(&arguments, &request) {
            ControlFlow::Break(output) => return Ok(ControlFlow::Break(output)),
            ControlFlow::Continue(admission) => admission,
        };
        request.deadline = deadline;
        Ok(ControlFlow::Continue(
            self.call_bound(
                request,
                via,
                caller,
                None,
                cancellation,
                Some(Box::new(arguments)),
            )
            .await,
        ))
    }

    pub(crate) async fn call_with(
        &self,
        request: RunnableRequest,
        via: Via,
        caller: Caller,
        metadata: Option<Value>,
        cancellation: CancellationToken,
    ) -> Answer<Value> {
        self.call_bound(request, via, caller, metadata, cancellation, None)
            .await
    }

    async fn call_bound(
        &self,
        request: RunnableRequest,
        via: Via,
        caller: Caller,
        metadata: Option<Value>,
        cancellation: CancellationToken,
        arguments: Option<Box<dyn Any + Send>>,
    ) -> Answer<Value> {
        let request = request.scoped_to(&caller);
        let authorship = caller.authorship.clone();
        let mut answer = self
            .dispatch(request, via, caller, metadata, cancellation, arguments)
            .await;
        if answer.envelope.caller.is_none() {
            answer.envelope.caller = authorship;
        }
        answer
    }
    /// Check a request against its row: it exists, has a request ID, names
    /// only known arguments, and the caller may run it.
    fn check_request<'a>(
        &'a self,
        request: &RunnableRequest,
        caller: &Caller,
    ) -> Result<(&'a OperationDescription, &'a Row), Failure> {
        let (description, row) = self.row(&request.operation).ok_or_else(|| {
            Failure::new(
                FailureKind::NotFound,
                format!("unknown operation {}", request.operation),
            )
        })?;
        self.validate_steps(&request.operation, &request.arguments)?;
        if request.request_id.is_empty() {
            return Err(bad_request("request_id must not be empty"));
        }
        if let Some(option) = crate::RequestOption::ALL
            .into_iter()
            .find(|option| option.used_by(request) && !self.accepts(*option))
        {
            return Err(bad_request(format!(
                "{} does not take {}",
                self.forms.product,
                option.name()
            )));
        }
        // Even a Request implementation that omits deny_unknown_fields cannot
        // silently accept an author or misspelled top-level argument.
        if let (Some(object), Some(properties)) = (
            request.arguments.as_object(),
            description.input_schema["properties"].as_object(),
        ) && (description.input_schema["additionalProperties"] == false
            || description
                .input_schema
                .get("additionalProperties")
                .is_none())
            && let Some(key) = object.keys().find(|key| !properties.contains_key(*key))
        {
            return Err(bad_request(format!("unknown argument {key}")));
        }
        if !matches!(row, Row::Request(_)) && description.spec.access > caller.access {
            return Err(Failure::new(
                FailureKind::Refused,
                format!(
                    "{} needs {} access",
                    description.spec.name,
                    description.spec.access.name()
                ),
            ));
        }
        Ok((description, row))
    }
    fn context(
        &self,
        request: &RunnableRequest,
        via: Via,
        caller: Caller,
        metadata: Option<Value>,
        cancellation: CancellationToken,
        policy: &Policy,
    ) -> RequestContext {
        RequestContext {
            via,
            request_id: request.request_id.clone(),
            cancellation: CancellationToken::new(),
            caller,
            request: Arc::new(request.clone()),
            lifetime: Arc::new(Mutex::new(ReadLifetime {
                phase: if policy.read_phase {
                    Phase::Reading
                } else {
                    Phase::OwnedWrite
                },
                deadline: if policy.read_phase {
                    request
                        .deadline
                        .duration(policy.default_read_deadline)
                        .map(|duration| Instant::now() + duration)
                } else {
                    None
                },
                parent: cancellation,
            })),
            cursor: request.cursor.clone(),
            fresh: request.fresh,
            format: request.format,
            metadata,
            forms: self.declarations.forms.clone(),
            progress: Arc::default(),
        }
    }
    async fn dispatch(
        &self,
        request: RunnableRequest,
        via: Via,
        caller: Caller,
        metadata: Option<Value>,
        cancellation: CancellationToken,
        arguments: Option<Box<dyn Any + Send>>,
    ) -> Answer<Value> {
        let (description, row) = match self.check_request(&request, &caller) {
            Ok(checked) => checked,
            Err(failure) => return Answer::error(failure),
        };
        let Row::Request(operation) = row else {
            return Answer::error(bad_request(match row {
                Row::Stream(_) => format!("{} is a stream; open it", request.operation),
                _ => format!("{} runs in the calling process", request.operation),
            }));
        };
        let arguments = arguments.map_or(
            RequestArguments::Wire(&request.arguments),
            RequestArguments::Decoded,
        );
        let prepared = match operation.prepare_answer(
            arguments,
            description.spec.access,
            self.deadlines.get(description.spec.latency),
            &caller,
        ) {
            Ok(prepared) => prepared,
            Err(failure) => return Answer::error(failure),
        };
        let PreparedAnswer { mut policy, run } = prepared;
        policy.access = policy
            .access
            .max(self.call_access(&request.operation, &request.arguments));
        if policy.access > caller.access() {
            return Answer::error(access_failure(&description.spec, policy.access));
        }
        let Some(run) = run else {
            return Answer::error(stream_transport_required());
        };
        if cancellation.is_cancelled() {
            return Answer::error(Failure::new(FailureKind::Cancelled, "request cancelled"));
        }
        let context = self.context(&request, via, caller, metadata, cancellation, &policy);
        let guard = context.cancellation.clone().drop_guard();
        let answer = tokio::select! {
            biased;
            failure = context.wait_for_read_stop() => {
                if failure.kind == FailureKind::Timeout { Ok(timeout_answer(&request, &context.progress)) } else { Err(failure) }
            },
            answer = run(context.clone()) => Ok(answer),
        };
        drop(guard);
        match answer {
            Ok(answer) => self.checked_answer(answer, &description.spec, operation.as_ref()),
            Err(failure) => Answer::error(failure),
        }
    }
    /// Open ordinary streams or the event delivery of a transfer request.
    /// Opening and every late event share one absolute deadline and cancellation.
    pub async fn open_stream(
        &self,
        request: RunnableRequest,
        via: Via,
        caller: Caller,
        cancellation: CancellationToken,
    ) -> Result<Events, Failure> {
        let request = request.scoped_to(&caller);
        let (description, row) = self.check_request(&request, &caller)?;
        let declared_deadline = self.deadlines.get(description.spec.latency);
        let no_event_delivery = || {
            bad_request(format!(
                "{} does not select event delivery",
                request.operation
            ))
        };
        let (mut policy, transfer) = match row {
            Row::Stream(_) => (
                Policy {
                    access: description.spec.access,
                    read_phase: true,
                    default_read_deadline: declared_deadline,
                },
                None,
            ),
            Row::Request(operation) => {
                let Some((policy, open)) = operation.prepare_stream(
                    &request.arguments,
                    description.spec.access,
                    declared_deadline,
                    &caller,
                )?
                else {
                    return Err(no_event_delivery());
                };
                (policy, Some(open))
            }
            Row::Local => return Err(no_event_delivery()),
        };
        policy.access = policy
            .access
            .max(self.call_access(&request.operation, &request.arguments));
        if policy.access > caller.access() {
            return Err(access_failure(&description.spec, policy.access));
        }
        if cancellation.is_cancelled() {
            return Err(Failure::new(FailureKind::Cancelled, "request cancelled"));
        }
        let context = self.context(&request, via, caller, None, cancellation, &policy);
        let guard = context.cancellation.clone().drop_guard();
        let open = match (row, transfer) {
            (Row::Stream(stream), None) => stream.open(request.arguments.clone(), context.clone()),
            (Row::Request(_), Some(open)) => open(context.clone()),
            _ => unreachable!("opening requires event delivery"),
        };
        let events = tokio::select! { biased; failure = context.wait_for_read_stop() => Err(failure), events = open => events }?;
        Ok(Events {
            events: Some(events),
            context,
            declarations: self.declarations.clone(),
            done: false,
            _guard: guard,
        })
    }

    fn checked_answer(
        &self,
        answer: Answer<Value>,
        spec: &OperationSpec,
        operation: &dyn ErasedOperation,
    ) -> Answer<Value> {
        let Answer {
            outcome,
            mut envelope,
        } = answer;
        let checked = |error: Failure| {
            let native = error
                .code
                .as_deref()
                .is_some_and(|code| operation.accepts_native_failure_code(code, error.kind));
            self.checked_failure(error, spec, native)
        };
        let outcome = match outcome {
            Outcome::Error(error) => Outcome::Error(checked(error)),
            Outcome::ErrorAfter { value, error } => Outcome::ErrorAfter {
                value,
                error: checked(error),
            },
            Outcome::Degraded { missing, .. } if missing.is_empty() => {
                Outcome::Error(Failure::new(
                    FailureKind::Io,
                    format!(
                        "operation {} answered degraded without naming what is missing",
                        spec.name
                    ),
                ))
            }
            other => other,
        };
        let degraded = matches!(outcome, Outcome::Degraded { .. });
        envelope.mark_lower_bounds(degraded);
        Answer { outcome, envelope }
    }
}

fn access_failure(spec: &OperationSpec, access: Access) -> Failure {
    Failure::new(
        FailureKind::Refused,
        format!("{} needs {} access", spec.name, access.name()),
    )
}
fn stream_transport_required() -> Failure {
    bad_request(
        "event delivery requires a streaming transport; request a bounded page for this call",
    )
}

fn timeout_failure(operation: &str, progress: &Mutex<Progress>) -> Failure {
    let progress = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let scanned = progress.rows_scanned.map_or_else(
        || "with rows scanned unknown".into(),
        |rows| format!("after {rows} rows scanned"),
    );
    let stage = if progress.stage.is_empty() {
        "setup"
    } else {
        &progress.stage
    };
    Failure::new(
        FailureKind::Timeout,
        format!("deadline passed during {stage} for {operation} {scanned}"),
    )
    .with_code(crate::DEADLINE_EXCEEDED)
    .with_hint("narrow the request or lift its deadline")
}

fn timeout_answer(request: &RunnableRequest, progress: &Mutex<Progress>) -> Answer<Value> {
    let failure = timeout_failure(&request.operation, progress);
    let progress = progress
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let mut answer = Answer::error(failure);
    if let Some(narrower) = progress.narrower {
        answer = answer.with_next("narrower request", narrower);
    }
    let mut lifted = request.clone();
    lifted.deadline = Deadline::None;
    answer.with_next("complete without a deadline", lifted)
}

/// Lowercase letters, digits and `separator`, not empty.
pub(crate) fn valid_word(word: &str, separator: char) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == separator)
}

/// Characters that reorder the text around them, so an answer could show
/// something other than what it contains (U+202E and the other overrides,
/// embeddings, isolates and marks).
fn bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// The first line of a failure as a person or model reads it:
/// `PREFIX (KIND: CODE): MESSAGE`. Answers use the prefix `error`; a
/// program reporting its own failure uses its name (`sinexctl`). The
/// product's code is shown beside the kind, since agents branch on it,
/// unless it only repeats the kind's name. Text is escaped for a terminal.
pub fn failure_line(prefix: &str, error: &Failure) -> String {
    match error
        .code
        .as_deref()
        .filter(|code| *code != error.kind.name())
    {
        Some(code) => format!(
            "{} ({}: {}): {}\n",
            terminal_text(prefix),
            error.kind.name(),
            terminal_text(code),
            terminal_text(&error.message)
        ),
        None => format!(
            "{} ({}): {}\n",
            terminal_text(prefix),
            error.kind.name(),
            terminal_text(&error.message)
        ),
    }
}

/// Text from a product made safe for a terminal: control characters are
/// written `\x1b`, bidirectional formatting characters `\u{202e}`; newlines
/// and tabs are kept.
pub(crate) fn terminal_text(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() && c != '\n' && c != '\t' {
            write!(out, "\\x{:02x}", c as u32).expect("writing to a String");
        } else if bidi_control(c) {
            write!(out, "\\u{{{:04x}}}", c as u32).expect("writing to a String");
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests;
