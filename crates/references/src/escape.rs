//! Percent-encoding of the characters that would end a part of a reference.
//!
//! Decoding is lenient about a `%` that does not start an escape: it stays a
//! literal `%`, so nothing typed is refused for it.

use std::{borrow::Cow, fmt};

/// Encode reserved characters using uppercase UTF-8 byte escapes. The predicate
/// sees the suffix starting at the current character so local forms can keep
/// literal percent signs and dots wherever they are unambiguous.
pub(crate) fn write_encoded(
    out: &mut impl fmt::Write,
    text: &str,
    reserved: impl Fn(&str, char) -> bool,
) -> fmt::Result {
    for (at, c) in text.char_indices() {
        if reserved(&text[at..], c) {
            let mut buffer = [0u8; 4];
            for byte in c.encode_utf8(&mut buffer).bytes() {
                write!(out, "%{byte:02X}")?;
            }
        } else {
            out.write_char(c)?;
        }
    }
    Ok(())
}

pub(crate) fn starts_escape(bytes: &[u8]) -> bool {
    matches!(bytes, [b'%', a, b, ..] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit())
}

/// Decodes `%XX` escapes. A `%` not followed by two hex digits is a literal
/// `%`. Fails only when the decoded bytes are not UTF-8.
pub(crate) fn decode(text: &str) -> Result<Cow<'_, str>, NotUtf8> {
    // The UTF-8 offset refers to decoded bytes, not to the percent-escaped input.
    let Ok(part) = percent_encoding::percent_decode_str(text).decode_utf8() else {
        return Err(NotUtf8);
    };
    Ok(part)
}

/// Decoded percent escapes that do not form UTF-8 text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NotUtf8;
