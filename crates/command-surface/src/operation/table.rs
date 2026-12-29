//! The handlers bound to declared operations, and the one dispatch every
//! surface calls them through.
use super::*;

enum Row {
    Request(Box<dyn ErasedOperation>),
    Local,
}

struct Policy {
    access: Access,
    read_phase: bool,
    default_read_deadline: Option<Duration>,
}

type RunRequest<'a> =
    Box<dyn FnOnce(RequestContext) -> OperationFuture<'a, Answer<Value>> + Send + 'a>;

/// A decoded request's policy, and its execution once dispatch admits it.
type PreparedAnswer<'a> = (Policy, RunRequest<'a>);

trait ErasedOperation: Send + Sync {
    fn accepts_native_failure_code(&self, code: &str, kind: FailureKind) -> bool;
    fn prepare_answer(
        &self,
        arguments: &Value,
        declared: Access,
        default_read_deadline: Option<Duration>,
        caller: &Caller,
    ) -> Result<PreparedAnswer<'_>, Failure>;
}
struct RequestHandler<O>(O);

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

    fn prepare_answer(
        &self,
        arguments: &Value,
        declared: Access,
        default_read_deadline: Option<Duration>,
        caller: &Caller,
    ) -> Result<PreparedAnswer<'_>, Failure> {
        let request: O::Request = serde_json::from_value(arguments.clone())
            .map_err(|error| bad_request(error.to_string()))?;
        let policy = policy(&self.0, &request, declared, default_read_deadline, caller);
        Ok((
            policy,
            Box::new(move |context| answer_request(&self.0, request, context)),
        ))
    }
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
        )?;
        self.rows[index] = Some(Row::Request(Box::new(RequestHandler(operation))));
        Ok(())
    }
    fn binding(&self, name: &str, input: Value, output: Value) -> Result<usize, Failure> {
        let index = self
            .declarations
            .index(name)
            .ok_or_else(|| bad_request(format!("unknown operation {name}")))?;
        let description = &self.declarations.descriptions()[index];
        if !matches!(description.spec.kind, OperationKind::Request { .. })
            || description.input_schema != input
            || description.output_schema != output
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
        let request = request.scoped_to(&caller);
        let authorship = caller.authorship.clone();
        let mut answer = self.dispatch(request, via, caller, cancellation).await;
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
        // A request row's access is checked once its typed policy is known.
        if matches!(row, Row::Local) && description.spec.access > caller.access {
            return Err(access_failure(&description.spec, description.spec.access));
        }
        Ok((description, row))
    }
    fn context(
        &self,
        request: &RunnableRequest,
        via: Via,
        caller: Caller,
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
            forms: self.declarations.forms.clone(),
            progress: Arc::default(),
        }
    }
    async fn dispatch(
        &self,
        request: RunnableRequest,
        via: Via,
        caller: Caller,
        cancellation: CancellationToken,
    ) -> Answer<Value> {
        let (description, row) = match self.check_request(&request, &caller) {
            Ok(checked) => checked,
            Err(failure) => return Answer::error(failure),
        };
        let Row::Request(operation) = row else {
            return Answer::error(bad_request(format!(
                "{} runs in the calling process",
                request.operation
            )));
        };
        let (mut policy, run) = match operation.prepare_answer(
            &request.arguments,
            description.spec.access,
            self.deadlines.get(description.spec.latency),
            &caller,
        ) {
            Ok(prepared) => prepared,
            Err(failure) => return Answer::error(failure),
        };
        policy.access = policy
            .access
            .max(self.call_access(&request.operation, &request.arguments));
        if policy.access > caller.access() {
            return Answer::error(access_failure(&description.spec, policy.access));
        }
        if cancellation.is_cancelled() {
            return Answer::error(Failure::new(FailureKind::Cancelled, "request cancelled"));
        }
        let context = self.context(&request, via, caller, cancellation, &policy);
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
