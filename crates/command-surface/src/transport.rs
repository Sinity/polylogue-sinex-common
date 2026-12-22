//! Transport adapters contain framing only. None builds an answer of its own.
use crate::{
    Answer, Caller, CancellationToken, Failure, FailureKind, OperationDeclarations, OperationTable,
    Via, bad_request,
};
use http::{Request as HttpRequest, Response as HttpResponse, StatusCode};
use serde::Serialize;
use serde_json::Value;

impl OperationDeclarations {
    /// Generated help: one line per listed row, with its usage.
    pub fn help(&self) -> String {
        self.descriptions()
            .iter()
            .filter(|d| d.spec.listed && !d.spec.command.is_empty())
            .map(|d| {
                format!(
                    "{} {}  {}\n",
                    self.product(),
                    crate::arguments::usage(d, self.cli_globals()),
                    d.spec.summary
                )
            })
            .collect()
    }
    /// One row's help: its usage, summary and each declared argument.
    pub fn help_for(&self, operation: &str) -> Option<String> {
        let description = self
            .descriptions()
            .iter()
            .find(|d| d.spec.name == operation && !d.spec.command.is_empty())?;
        let mut text = format!(
            "{} {}\n{}\n",
            self.product(),
            crate::arguments::usage(description, self.cli_globals()),
            description.spec.summary
        );
        for argument in self.cli_arguments(operation).ok()? {
            let argument = &argument.spec;
            text.push_str(&format!(
                "  {}  {}\n",
                match argument.form {
                    crate::ArgumentForm::Positional
                    | crate::ArgumentForm::Words
                    | crate::ArgumentForm::Rest => argument.name.to_uppercase(),
                    _ => argument.flag(),
                },
                argument.help
            ));
        }
        for ((row, argument), steps) in &self.forms().steps {
            if row == operation {
                text.push_str(&format!("  {argument}:\n"));
                for verb in steps.verbs() {
                    text.push_str(&format!("    {}\n", verb.signature()));
                }
            }
        }
        Some(text)
    }
    /// Command words of listed rows that start with `prefix`.
    pub fn complete(&self, prefix: &str) -> Vec<String> {
        self.descriptions()
            .iter()
            .filter(|d| d.spec.listed && !d.spec.command.is_empty())
            .map(|d| d.spec.command.join(" "))
            .filter(|command| command.starts_with(prefix))
            .collect()
    }
}

impl OperationTable {
    /// HTTP body is the request envelope. One route per operation
    /// and `/v1` are generated; GET discovery requires no product handler.
    /// Authentication and origin validation happen before calling this adapter.
    pub async fn http(
        &self,
        request: HttpRequest<Vec<u8>>,
        cancellation: CancellationToken,
    ) -> HttpResponse<Vec<u8>> {
        self.http_as(request, Caller::default(), cancellation).await
    }
    pub async fn http_as(
        &self,
        request: HttpRequest<Vec<u8>>,
        caller: Caller,
        cancellation: CancellationToken,
    ) -> HttpResponse<Vec<u8>> {
        if request.method() == http::Method::GET && request.uri().path() == "/v1/commands" {
            return json_response(200, &self.descriptions());
        }
        let path = request.uri().path().to_owned();
        let answer = if request.method() != http::Method::POST {
            Answer::error(bad_request("operations use POST with a request envelope"))
        } else {
            let content_type = request
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.split(';').next())
                .map(str::trim);
            let envelope = match content_type {
                Some("application/json") => serde_json::from_slice::<Value>(request.body())
                    .map_err(|e| bad_request(e.to_string())),
                Some("application/x-www-form-urlencoded") => decode_form_request(request.body()),
                _ => Err(bad_request(
                    "content-type must be application/json or application/x-www-form-urlencoded",
                )),
            };
            // Only a computed authorship names an author; an HTTP caller the
            // server did not identify is unattributed, never the operator.
            let author = caller
                .authorship()
                .map(|a| &a.author)
                .unwrap_or(&crate::Author::Unattributed);
            let envelope = envelope.and_then(|value| self.parse_http_call(value, author));
            match envelope {
                Err(error) => Answer::error(error),
                Ok(envelope) => {
                    let spec = self.spec_named(&envelope.operation);
                    let matches = spec.is_some_and(|spec| {
                        spec.http_route
                            .as_deref()
                            .is_some_and(|route| path == "/v1" || route == path)
                    });
                    if matches {
                        self.call_as(envelope, Via::Web, caller, cancellation).await
                    } else {
                        Answer::error(Failure::new(
                            FailureKind::NotFound,
                            "route does not match operation",
                        ))
                    }
                }
            }
        };
        // Cancelled/not_running have no HTTP status in the shared table. If a
        // response can still be sent, the transport reports their error at 500.
        json_response(answer.http_status().unwrap_or(500), &answer)
    }
}
fn decode_form_request(bytes: &[u8]) -> Result<Value, Failure> {
    let text = std::str::from_utf8(bytes).map_err(|e| bad_request(e.to_string()))?;
    let mut request = None;
    for pair in text.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_form_component(key)? != "request" || request.is_some() {
            return Err(bad_request("form requires exactly one request field"));
        }
        request = Some(decode_form_component(value)?);
    }
    serde_json::from_str(&request.ok_or_else(|| bad_request("missing request field"))?)
        .map_err(|e| bad_request(e.to_string()))
}
fn decode_form_component(value: &str) -> Result<String, Failure> {
    let bytes = value.as_bytes();
    let mut decoded = vec![];
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => decoded.push(b' '),
            b'%' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .ok_or_else(|| bad_request("incomplete form escape"))?;
                let high = (hex[0] as char)
                    .to_digit(16)
                    .ok_or_else(|| bad_request("invalid form escape"))?;
                let low = (hex[1] as char)
                    .to_digit(16)
                    .ok_or_else(|| bad_request("invalid form escape"))?;
                decoded.push((high * 16 + low) as u8);
                i += 2;
            }
            byte => decoded.push(byte),
        }
        i += 1;
    }
    String::from_utf8(decoded).map_err(|e| bad_request(e.to_string()))
}
fn json_response<T: Serialize>(status: u16, value: &T) -> HttpResponse<Vec<u8>> {
    let body = serde_json::to_vec(value).expect("wire types serialize");
    HttpResponse::builder()
        .status(StatusCode::from_u16(status).expect("failure table has valid HTTP statuses"))
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::CACHE_CONTROL, "no-store")
        .body(body)
        .expect("static headers are valid")
}

/// Quote one CLI argument so the generated command runs as given in a POSIX shell.
pub fn quote_argument(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./:".contains(c))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}
