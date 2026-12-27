//! Typed operations and one dispatch boundary shared by every adapter.
use crate::{
    Answer, Authorship, Deadline, Failure, FailureKind, LatencyClass, Outcome, RunnableRequest,
    Via, bad_request,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    any::Any,
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

mod declarations;
mod table;
pub use declarations::{
    Deadlines, DeclarationsBuilder, OperationDeclarations, OperationDescription,
};
pub(crate) use declarations::{Forms, GLOBAL_FLAGS};
pub use table::OperationTable;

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
    /// checked by its row at dispatch, and the row's `input_schema` holds it.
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
    access: Access,
}
impl Default for Caller {
    fn default() -> Self {
        Self {
            scope: String::new(),
            identity: None,
            authorship: None,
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
