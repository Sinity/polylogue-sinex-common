use command_surface::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

#[derive(Deserialize, Serialize, JsonSchema)]
struct Input {
    unbounded: bool,
}

struct Probe(mpsc::UnboundedSender<RequestContext>);
impl Operation for Probe {
    type Request = Input;
    type Response = bool;
    fn default_read_deadline(
        &self,
        request: &Input,
        declared: Option<Duration>,
    ) -> Option<Duration> {
        if request.unbounded { None } else { declared }
    }
    fn execute(&self, _: Input, context: RequestContext) -> OperationFuture<'_, Answer<bool>> {
        Box::pin(async move {
            self.0.send(context).unwrap();
            std::future::pending().await
        })
    }
}
struct Fixture {
    table: Arc<OperationTable>,
    contexts: mpsc::UnboundedReceiver<RequestContext>,
}
impl Fixture {
    /// Start the request and return the context its handler was given.
    async fn start(
        &mut self,
        request: RunnableRequest,
        cancellation: CancellationToken,
    ) -> (RequestContext, tokio::task::JoinHandle<Answer<Value>>) {
        let table = self.table.clone();
        let running =
            tokio::spawn(async move { table.call(request, Via::Cli, cancellation).await });
        (self.contexts.recv().await.unwrap(), running)
    }
}
fn fixture() -> Fixture {
    let mut deadlines = Deadlines::default();
    deadlines.set(LatencyClass::Read, Some(Duration::from_millis(250)));
    let mut declarations = OperationDeclarations::builder("example", deadlines);
    declarations
        .declare_tool(ToolFamily {
            name: "query".into(),
            access: command_surface::Access::Read,
            description: "Read values".into(),
            open_world: false,
            idempotent: true,
            destructive: true,
        })
        .unwrap();
    declarations
        .declare::<Input, bool>(
            OperationSpec::request(
                "read",
                &["read"],
                "query",
                "Read values",
                "Exercise typed default deadlines",
            ),
            |value, _| value.to_string(),
        )
        .unwrap();
    let mut table = OperationTable::new(declarations.finish());
    let (sender, contexts) = mpsc::unbounded_channel();
    table.bind("read", Probe(sender)).unwrap();
    Fixture {
        table: Arc::new(table),
        contexts,
    }
}
fn request(unbounded: bool, deadline: Deadline) -> RunnableRequest {
    let mut request = RunnableRequest::new("read", json!({"unbounded":unbounded}), "original");
    request.deadline = deadline;
    request
}
fn failure(answer: &Answer<Value>) -> &Failure {
    answer.failure().expect("timeout or cancellation")
}

#[tokio::test(start_paused = true)]
async fn a_request_keeps_its_declared_default_and_timeout_names_the_operation() {
    let mut fixture = fixture();
    let original = request(false, Deadline::Default);
    let started = tokio::time::Instant::now();
    let (context, running) = fixture
        .start(original.clone(), CancellationToken::new())
        .await;
    assert_eq!(context.request(), &original);
    assert_eq!(
        context.read_deadline(),
        Some(started + Duration::from_millis(250))
    );
    tokio::time::advance(Duration::from_millis(250)).await;
    let answer = running.await.unwrap();
    assert_eq!(failure(&answer).kind, FailureKind::Timeout);
    assert!(failure(&answer).retryable);
    assert!(failure(&answer).message.contains("during setup for read"));
    assert!(failure(&answer).message.contains("rows scanned unknown"));
    assert_eq!(
        answer.envelope.next.last().unwrap().request.deadline,
        Deadline::None
    );
}

#[tokio::test(start_paused = true)]
async fn an_unbounded_request_still_stops_when_its_caller_cancels() {
    // Unbounded by its typed default, or by an explicit null.
    for request in [
        request(true, Deadline::Default),
        request(false, Deadline::None),
    ] {
        let mut fixture = fixture();
        let parent = CancellationToken::new();
        let (context, running) = fixture.start(request, parent.clone()).await;
        assert_eq!(context.read_deadline(), None);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(!running.is_finished());
        parent.cancel();
        assert_eq!(
            failure(&running.await.unwrap()).kind,
            FailureKind::Cancelled
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_explicit_deadline_overrides_an_unbounded_default() {
    let mut fixture = fixture();
    let expired = fixture
        .table
        .call(
            request(true, Deadline::Milliseconds(0)),
            Via::Cli,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(failure(&expired).kind, FailureKind::Timeout);
    assert!(fixture.contexts.try_recv().is_err());
    let started = tokio::time::Instant::now();
    let (context, running) = fixture
        .start(
            request(true, Deadline::Milliseconds(50)),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        context.read_deadline(),
        Some(started + Duration::from_millis(50))
    );
    tokio::time::advance(Duration::from_millis(50)).await;
    assert_eq!(failure(&running.await.unwrap()).kind, FailureKind::Timeout);
}
