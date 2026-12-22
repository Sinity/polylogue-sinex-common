use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {}
fn spec(name: &str) -> OperationSpec {
    OperationSpec {
        failures: vec![FailureKind::StoppedEarly],
        ..OperationSpec::request(
            name,
            &[name],
            "query",
            "Synthetic read",
            "Exercise typed request lifetime",
        )
    }
}
fn builder() -> DeclarationsBuilder {
    let mut declarations = OperationDeclarations::builder("example", Deadlines::default());
    declarations
        .declare_tool(ToolFamily {
            name: "query".into(),
            access: command_surface::Access::Read,
            description: "Read".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    declarations
}
fn timed(name: &str, arguments: Value) -> RunnableRequest {
    let mut request = RunnableRequest::new(name, arguments, "request");
    request.deadline = Deadline::Milliseconds(1000);
    request
}
fn error(answer: &Answer<Value>) -> &Failure {
    let Outcome::Error(failure) = &answer.outcome else {
        panic!("expected a failure")
    };
    failure
}

struct Mutation {
    entered: mpsc::UnboundedSender<RequestContext>,
    owned: mpsc::UnboundedSender<()>,
    proceed: Arc<Notify>,
    acknowledge: Arc<Notify>,
    effects: Arc<AtomicUsize>,
}
impl Operation for Mutation {
    type Request = Input;
    type Response = bool;
    fn execute(&self, _: Input, context: RequestContext) -> OperationFuture<'_, Answer<bool>> {
        Box::pin(async move {
            self.entered.send(context.clone()).unwrap();
            self.proceed.notified().await;
            if let Err(failure) = context.finish_read_phase() {
                return Answer::error(failure);
            }
            self.effects.fetch_add(1, Ordering::SeqCst);
            self.owned.send(()).unwrap();
            self.acknowledge.notified().await;
            Answer::ok(true)
        })
    }
}
struct Fixture {
    table: Arc<OperationTable>,
    entered: mpsc::UnboundedReceiver<RequestContext>,
    owned: mpsc::UnboundedReceiver<()>,
    proceed: Arc<Notify>,
    acknowledge: Arc<Notify>,
    effects: Arc<AtomicUsize>,
}
fn mutation() -> Fixture {
    let (entered, receive) = mpsc::unbounded_channel();
    let (owned, ownership) = mpsc::unbounded_channel();
    let proceed = Arc::new(Notify::new());
    let acknowledge = Arc::new(Notify::new());
    let effects = Arc::new(AtomicUsize::new(0));
    let mut declarations = builder();
    declarations
        .declare::<Input, bool>(spec("write"), |value, _style| value.to_string())
        .unwrap();
    let mut table = OperationTable::new(declarations.finish());
    table
        .bind(
            "write",
            Mutation {
                entered,
                owned,
                proceed: proceed.clone(),
                acknowledge: acknowledge.clone(),
                effects: effects.clone(),
            },
        )
        .unwrap();
    Fixture {
        table: Arc::new(table),
        entered: receive,
        owned: ownership,
        proceed,
        acknowledge,
        effects,
    }
}

#[tokio::test(start_paused = true)]
async fn expired_read_cannot_proceed_even_before_timer_task_polls() {
    let mut fixture = mutation();
    let table = fixture.table.clone();
    let request = timed("write", json!({}));
    let accepted = request.clone();
    let running = tokio::spawn(async move {
        table
            .call(request, Via::Cli, CancellationToken::new())
            .await
    });
    let context = fixture.entered.recv().await.unwrap();
    assert_eq!(
        serde_json::to_value(context.request()).unwrap(),
        serde_json::to_value(accepted).unwrap()
    );
    assert!(context.read_deadline().is_some());
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(
        context.finish_read_phase().unwrap_err().kind,
        FailureKind::Timeout
    );
    fixture.proceed.notify_one();
    assert_eq!(error(&running.await.unwrap()).kind, FailureKind::Timeout);
    assert_eq!(fixture.effects.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn owned_write_returns_actual_acknowledgement_after_deadline_and_cancellation() {
    let mut fixture = mutation();
    let table = fixture.table.clone();
    let cancellation = CancellationToken::new();
    let parent = cancellation.clone();
    let running = tokio::spawn(async move {
        table
            .call(timed("write", json!({})), Via::Cli, parent)
            .await
    });
    let context = fixture.entered.recv().await.unwrap();
    fixture.proceed.notify_one();
    fixture.owned.recv().await.unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    cancellation.cancel();
    tokio::task::yield_now().await;
    assert!(!running.is_finished());
    assert!(context.finish_read_phase().is_ok());
    assert_eq!(fixture.effects.load(Ordering::SeqCst), 1);
    fixture.acknowledge.notify_one();
    assert_eq!(running.await.unwrap().value(), Some(&json!(true)));
}

#[tokio::test]
async fn cancellation_winning_before_proceed_forbids_the_effect() {
    let mut fixture = mutation();
    let table = fixture.table.clone();
    let cancellation = CancellationToken::new();
    let parent = cancellation.clone();
    let running = tokio::spawn(async move {
        table
            .call(timed("write", json!({})), Via::Cli, parent)
            .await
    });
    let context = fixture.entered.recv().await.unwrap();
    cancellation.cancel();
    assert_eq!(
        context.finish_read_phase().unwrap_err().kind,
        FailureKind::Cancelled
    );
    fixture.proceed.notify_one();
    assert_eq!(error(&running.await.unwrap()).kind, FailureKind::Cancelled);
    assert_eq!(fixture.effects.load(Ordering::SeqCst), 0);
}

struct DirectWrite;
impl Operation for DirectWrite {
    type Request = Input;
    type Response = bool;
    fn has_read_phase(&self, _: &Input) -> bool {
        false
    }
    fn execute(&self, _: Input, context: RequestContext) -> OperationFuture<'_, Answer<bool>> {
        Box::pin(async move { Answer::ok(context.read_deadline().is_none()) })
    }
}
#[tokio::test]
async fn typed_no_read_policy_is_selected_before_starting_a_read_timer() {
    let mut declarations = builder();
    declarations
        .declare::<Input, bool>(spec("direct"), |value, _style| value.to_string())
        .unwrap();
    let mut table = OperationTable::new(declarations.finish());
    table.bind("direct", DirectWrite).unwrap();
    let mut request = timed("direct", json!({}));
    request.deadline = Deadline::Milliseconds(0);
    assert_eq!(
        table
            .call(request, Via::Cli, CancellationToken::new())
            .await
            .value(),
        Some(&json!(true))
    );
}

struct CallerAccess(Arc<AtomicUsize>);
impl Operation for CallerAccess {
    type Request = Input;
    type Response = bool;
    fn required_access(&self, _: &Input, _: Access, caller: &Caller) -> Access {
        if caller.identity::<bool>() == Some(&true) {
            Access::Write
        } else {
            Access::Read
        }
    }
    fn execute(&self, _: Input, _: RequestContext) -> OperationFuture<'_, Answer<bool>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Answer::ok(true) })
    }
}
#[tokio::test]
async fn typed_access_policy_reads_authenticated_caller_before_execution() {
    let effects = Arc::new(AtomicUsize::new(0));
    let mut declarations = builder();
    declarations
        .declare_tool(ToolFamily {
            name: "write".into(),
            access: Access::Write,
            description: "Write".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    let mut declaration = spec("context");
    declaration.access = Access::Write;
    declaration.kind = command_surface::OperationKind::Request {
        tool: Some("write".into()),
    };
    declarations
        .declare::<Input, bool>(declaration, |value, _style| value.to_string())
        .unwrap();
    let mut table = OperationTable::new(declarations.finish());
    table
        .bind("context", CallerAccess(effects.clone()))
        .unwrap();
    let refused = table
        .call_as(
            timed("context", json!({})),
            Via::Mcp,
            Caller::authenticated("synthetic", true),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(error(&refused).kind, FailureKind::Refused);
    assert_eq!(effects.load(Ordering::SeqCst), 0);
    assert_eq!(
        table
            .call(
                timed("context", json!({})),
                Via::Cli,
                CancellationToken::new()
            )
            .await
            .value(),
        Some(&json!(true))
    );
    assert_eq!(effects.load(Ordering::SeqCst), 1);
}

struct Answering;
impl Operation for Answering {
    type Request = Input;
    type Response = bool;
    fn execute(&self, _: Input, _: RequestContext) -> OperationFuture<'_, Answer<bool>> {
        Box::pin(async { Answer::ok(true) })
    }
}

#[test]
fn a_table_names_every_declared_operation_left_without_a_handler() {
    let mut declarations = builder();
    for name in ["first", "second"] {
        declarations
            .declare::<Input, bool>(spec(name), |value, _style| value.to_string())
            .unwrap();
    }
    declarations
        .declare_local::<Input>(OperationSpec {
            kind: OperationKind::Local,
            http_route: None,
            ..OperationSpec::request("here", &["here"], "query", "Local", "Runs locally")
        })
        .unwrap();
    let mut table = OperationTable::new(declarations.finish());
    assert_eq!(table.unbound(), ["first", "second"]);
    let failure = table.check_bound().unwrap_err();
    assert_eq!(failure.kind, FailureKind::NotConfigured);
    assert!(
        failure.message.contains("first, second"),
        "{}",
        failure.message
    );
    table.bind("second", Answering).unwrap();
    assert_eq!(table.unbound(), ["first"]);
    assert!(table.check_bound().is_err());
    table.bind("first", Answering).unwrap();
    assert!(table.unbound().is_empty());
    table.check_bound().unwrap();
}
