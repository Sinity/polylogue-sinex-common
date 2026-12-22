//! The command line as a product composes it from the table: parse, call,
//! render. The shared crate keeps no in-process command line of its
//! own; these tests use this one to reach every surface the same way.
use command_surface::*;

/// What a command line printed and its exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Printed {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u8,
}

/// Run a command line in this process and collect what it prints: a value's
/// text on `stdout` and the envelope's lines on `stderr`, or all of it on
/// `stdout` as JSON with `--json`. A local row is the product's own to run:
/// dispatch on `parse_cli` first.
pub async fn cli(
    table: &OperationTable,
    args: &[String],
    request_id: impl Into<String>,
    cancellation: CancellationToken,
) -> Printed {
    if args == ["--help"] {
        return Printed {
            stdout: table.help(),
            stderr: String::new(),
            exit_code: 0,
        };
    }
    let parsed = table.parse_cli(args, request_id);
    let json = parsed
        .as_ref()
        .map_or_else(|_| args.iter().any(|a| a == "--json"), |p| p.json);
    let (request, answer) = match parsed {
        Err(error) => (None, Answer::error(error)),
        Ok(parsed) => {
            let answer = table
                .call(parsed.request.clone(), Via::Cli, cancellation)
                .await;
            (Some(parsed.request), answer)
        }
    };
    if json {
        return Printed {
            stdout: format!(
                "{}\n",
                serde_json::to_string(&answer).expect("JSON value serializes")
            ),
            stderr: String::new(),
            exit_code: answer.exit_code(),
        };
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
    let exit_code = answer.exit_code();
    let (stdout, stderr) = if answer.is_error() {
        (String::new(), format!("{value_text}{footer}"))
    } else {
        (value_text, footer)
    };
    Printed {
        stdout,
        stderr,
        exit_code,
    }
}
