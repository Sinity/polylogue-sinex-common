//! Stream positions, SSE encoding and incremental decoding.
use crate::{Failure, bad_request};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a product's stream of changes stands: the generation of its index
/// and the commit counter within it. Counters order positions only within
/// one generation; a rebuilt index starts a new one. An event's ID, a read's
/// position and a seen mark all use it, written `generation:counter`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub generation: String,
    pub counter: u64,
}
impl Position {
    pub fn new(generation: impl Into<String>, counter: u64) -> Self {
        Self {
            generation: generation.into(),
            counter,
        }
    }
}
impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.generation, self.counter)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub id: Option<String>,
    pub event: String,
    pub data: String,
    pub retry: Option<u64>,
}
impl SseEvent {
    fn validate(&self) -> Result<(), Failure> {
        if self.event.contains(['\r', '\n'])
            || self
                .id
                .as_ref()
                .is_some_and(|id| id.contains(['\r', '\n', '\0']))
        {
            return Err(bad_request("SSE event and id must each be one line"));
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<String, Failure> {
        self.validate()?;
        let mut out = String::new();
        if let Some(id) = &self.id {
            out.push_str("id: ");
            out.push_str(id);
            out.push('\n');
        }
        out.push_str("event: ");
        out.push_str(&self.event);
        out.push('\n');
        if let Some(retry) = self.retry {
            out.push_str(&format!("retry: {retry}\n"));
        }
        // Normalize line endings as the EventSource algorithm does.
        for line in self
            .data
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
        {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        Ok(out)
    }
}

/// Stateful byte decoder. It retains split UTF-8 and split CRLF between reads.
pub struct SseDecoder {
    buffer: Vec<u8>,
    current: Option<SseEvent>,
    last_id: Option<String>,
    data: Vec<String>,
    first_line: bool,
}
impl Default for SseDecoder {
    fn default() -> Self {
        Self {
            buffer: vec![],
            current: None,
            last_id: None,
            data: vec![],
            first_line: true,
        }
    }
}
impl SseDecoder {
    pub fn new() -> Self {
        Self {
            first_line: true,
            ..Self::default()
        }
    }
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>, Failure> {
        self.buffer.extend_from_slice(bytes);
        let mut result = vec![];
        while let Some(index) = self.buffer.iter().position(|b| matches!(b, b'\r' | b'\n')) {
            if self.buffer[index] == b'\r' && index + 1 == self.buffer.len() {
                break;
            }
            let end = index
                + if self.buffer[index] == b'\r' && self.buffer.get(index + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
            let line = std::str::from_utf8(&self.buffer[..index])
                .map_err(|e| bad_request(format!("invalid SSE UTF-8: {e}")))?
                .to_string();
            self.buffer.drain(..end);
            let line = if self.first_line {
                self.first_line = false;
                line.trim_start_matches('\u{feff}')
            } else {
                &line
            };
            if line.is_empty() {
                if !self.data.is_empty() {
                    let mut event = self.current.take().unwrap_or_else(|| SseEvent {
                        id: self.last_id.clone(),
                        event: "message".into(),
                        data: String::new(),
                        retry: None,
                    });
                    event.data = self.data.join("\n");
                    self.data.clear();
                    if event.event.is_empty() {
                        event.event = "message".into();
                    }
                    result.push(event);
                } else {
                    self.current = None;
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            let current = self.current.get_or_insert_with(|| SseEvent {
                id: self.last_id.clone(),
                event: "message".into(),
                data: String::new(),
                retry: None,
            });
            match field {
                "data" => self.data.push(value.into()),
                "event" => current.event = value.into(),
                "id" if !value.contains('\0') => {
                    self.last_id = Some(value.into());
                    current.id = Some(value.into());
                }
                "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                    current.retry = value.parse().ok()
                }
                _ => {}
            }
        }
        Ok(result)
    }
}
