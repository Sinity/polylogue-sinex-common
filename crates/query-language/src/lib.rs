//! Pure query mechanics shared by product-owned catalogs and compilers.
#[cfg(test)]
extern crate self as query_language;
pub mod ast;
pub mod bind;
pub mod catalog;
mod check;
#[cfg(feature = "conformance")]
pub mod compiler_cases;
pub mod complete;
#[cfg(feature = "conformance")]
pub mod conformance;
pub mod coverage;
pub mod cursor;
pub mod depth;
pub mod diff;
pub mod format;
pub mod fusion;
pub mod glob;
pub mod identity;
pub mod number;
pub mod parse;
pub mod scope;
pub mod semantics;
pub mod time;

use serde::{Deserialize, Serialize};

/// Stable language refusal kinds. `command_surface::Failure` converts each to
/// its shared failure kind; a compiler adds its own kinds at its own boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    InvalidQuery,
    UnknownField,
    BadValue,
    NotAQuery,
    Ambiguous,
    StaleCursor,
}

impl ErrorKind {
    pub const ALL: [Self; 6] = [
        Self::InvalidQuery,
        Self::UnknownField,
        Self::BadValue,
        Self::NotAQuery,
        Self::Ambiguous,
        Self::StaleCursor,
    ];
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidQuery => "invalid_query",
            Self::UnknownField => "unknown_field",
            Self::BadValue => "bad_value",
            Self::NotAQuery => "not_a_query",
            Self::Ambiguous => "ambiguous",
            Self::StaleCursor => "stale_cursor",
        }
    }
}

/// A byte-positioned refusal, with an executable correction where one exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    /// UTF-8 byte offset of the refused text.
    pub position: usize,
    /// Byte length of the refused text; zero marks a position between tokens.
    #[serde(default)]
    pub length: usize,
    /// A corrected query that parses, binds and runs as given.
    pub suggestion: Option<String>,
    /// The readings of an ambiguous input, or the known names nearest an unknown one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    pub hint: Option<String>,
    pub retryable: bool,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>, position: usize) -> Self {
        Self {
            kind,
            message: message.into(),
            position,
            length: 0,
            suggestion: None,
            candidates: Vec::new(),
            hint: None,
            retryable: false,
        }
    }
    pub fn candidates(mut self, candidates: Vec<String>) -> Self {
        self.candidates = candidates;
        self
    }
    pub fn suggestion(mut self, query: impl Into<String>) -> Self {
        self.suggestion = Some(query.into());
        self
    }
    pub fn hint(mut self, text: impl Into<String>) -> Self {
        self.hint = Some(text.into());
        self
    }
    pub fn length(mut self, length: usize) -> Self {
        self.length = length;
        self
    }
    /// The message, then the source line and a caret under the refused text.
    pub fn diagnostic(&self, source: &str) -> String {
        format!(
            "{}\n{}",
            self.message,
            caret(source, self.position, self.length)
        )
    }
}

/// The line of `source` that holds the `length` bytes at `position`, and
/// under it `^` for each of their characters on that line (at least one).
/// Positions inside a character move back to its start.
pub fn caret(source: &str, position: usize, length: usize) -> String {
    let offset = floor_char_boundary(source, position.min(source.len()));
    let start = source[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |i| offset + i);
    let column = source[start..offset].chars().count();
    let caret_end = floor_char_boundary(source, (offset + length).min(end));
    let width = source[offset..caret_end].chars().count().max(1);
    format!(
        "{}\n{}{}",
        &source[start..end],
        " ".repeat(column),
        "^".repeat(width)
    )
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}
