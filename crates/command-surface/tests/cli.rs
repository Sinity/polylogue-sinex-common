//! The command line as a product composes it from the table: parse, call or
//! stream, render. The shared crate keeps no in-process command line of its
//! own; these tests use this one to reach every surface the same way.
use command_surface::*;
use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt};

/// What a command line printed and its exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Printed {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u8,
}

/// One line a socket sends for a stream: an event, or the answer that ends it.
#[derive(Clone, Debug, PartialEq)]
pub enum SocketLine {
    Event(Value),
    End(Box<Answer<Value>>),
}
impl SocketLine {
    pub fn parse(line: &str) -> Result<Self, Failure> {
        let value: Value =
            serde_json::from_str(line).map_err(|e| Failure::new(FailureKind::Io, e.to_string()))?;
        match value.as_object() {
            Some(object) if object.len() == 1 && object.contains_key("event") => {
                Ok(Self::Event(value["event"].clone()))
            }
            _ => serde_json::from_value(value)
                .map(|answer| Self::End(Box::new(answer)))
                .map_err(|e| Failure::new(FailureKind::Io, e.to_string())),
        }
    }
}

pub async fn cli(
    table: &OperationTable,
    args: &[String],
    request_id: impl Into<String>,
    cancellation: CancellationToken,
) -> Printed {
    cli_as(table, args, request_id, Caller::default(), cancellation).await
}
/// Run a command line in this process and collect what it prints.
async fn cli_as(
    table: &OperationTable,
    args: &[String],
    request_id: impl Into<String>,
    caller: Caller,
    cancellation: CancellationToken,
) -> Printed {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit_code = cli_write(
        table,
        args,
        request_id,
        caller,
        cancellation,
        &mut stdout,
        &mut stderr,
    )
    .await
    .expect("writing to memory does not fail");
    Printed {
        stdout: String::from_utf8(stdout).expect("rendered text is UTF-8"),
        stderr: String::from_utf8(stderr).expect("rendered text is UTF-8"),
        exit_code,
    }
}
/// Run a command line in this process, writing as it goes: a request
/// row's value text to `stdout` and the envelope's lines to `stderr`
/// (all of it to `stdout` as JSON with `--json`), and a stream's events
/// to `stdout` as each arrives. Returns the exit code. A local row is the
/// product's own to run: dispatch on `parse_cli` first.
pub async fn cli_write<O, E>(
    table: &OperationTable,
    args: &[String],
    request_id: impl Into<String>,
    caller: Caller,
    cancellation: CancellationToken,
    stdout: &mut O,
    stderr: &mut E,
) -> std::io::Result<u8>
where
    O: AsyncWrite + Unpin,
    E: AsyncWrite + Unpin,
{
    if args == ["--help"] {
        stdout.write_all(table.help().as_bytes()).await?;
        stdout.flush().await?;
        return Ok(0);
    }
    let parsed = table.parse_cli(args, request_id);
    let json = parsed
        .as_ref()
        .map_or_else(|_| args.iter().any(|a| a == "--json"), |p| p.json);
    let (request, answer) = match parsed {
        Err(error) => (None, Answer::error(error)),
        Ok(parsed) => {
            let request = parsed.request.clone();
            let operation = request.operation.clone();
            match table.streaming(&request) {
                Err(failure) => (Some(request), Answer::error(failure)),
                Ok(true) => (
                    None,
                    write_stream(table, parsed.request, caller, cancellation, json, stdout).await?,
                ),
                Ok(false) => {
                    let answer = if parsed.kind == OperationKind::Local {
                        Answer::error(Failure::new(
                            FailureKind::BadRequest,
                            format!("{operation} runs in the calling process"),
                        ))
                    } else {
                        table
                            .call_as(parsed.request, Via::Cli, caller, cancellation)
                            .await
                    };
                    (Some(request), answer)
                }
            }
        }
    };
    if json {
        let line = format!(
            "{}\n",
            serde_json::to_string(&answer).expect("JSON value serializes")
        );
        stdout.write_all(line.as_bytes()).await?;
        stdout.flush().await?;
        return Ok(answer.exit_code());
    }
    // The command line's text is never JSON rows: `--json` printed above.
    let request = request.map(|mut request| {
        request.format = Format::Text;
        request
    });
    let RenderedAnswer {
        answer,
        value_text,
        footer,
    } = table.render_answer(Via::Cli, request.as_ref(), answer, TextStyle::Plain);
    if answer.is_error() {
        stderr
            .write_all(format!("{value_text}{footer}").as_bytes())
            .await?;
    } else {
        stdout.write_all(value_text.as_bytes()).await?;
        stderr.write_all(footer.as_bytes()).await?;
    }
    stdout.flush().await?;
    stderr.flush().await?;
    Ok(answer.exit_code())
}
/// Run a stream to its end, writing each event as it arrives: rendered,
/// or as an `{"event": …}` line with `--json`. The answer that ends it is
/// ok with no value of its own.
async fn write_stream<O: AsyncWrite + Unpin>(
    table: &OperationTable,
    request: RunnableRequest,
    caller: Caller,
    cancellation: CancellationToken,
    json: bool,
    stdout: &mut O,
) -> std::io::Result<Answer<Value>> {
    let operation = request.operation.clone();
    let mut events = match table
        .open_stream(request, Via::Cli, caller, cancellation)
        .await
    {
        Ok(events) => events,
        Err(failure) => return Ok(Answer::error(failure)),
    };
    while let Some(event) = events.next().await {
        let line = match event {
            Err(failure) => return Ok(Answer::error(failure)),
            Ok(event) if json => format!("{}\n", json!({ "event": event })),
            Ok(event) => match table.render_event(&operation, event, TextStyle::Plain) {
                Ok(line) => line,
                Err(failure) => return Ok(Answer::error(failure)),
            },
        };
        stdout.write_all(line.as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(Answer::ok(Value::Null))
}
