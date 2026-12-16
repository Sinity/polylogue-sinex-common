//! Percent-encoding with the character sets the reference grammar uses.
//!
//! Every printed form encodes only the characters that would end its part
//! (`@`, `#`, `%`, whitespace and control characters in a reference; anything
//! but unreserved characters in a selector value or a URL path segment).
//! Decoding is lenient about a `%` that does not start an escape: it stays a
//! literal `%`, and printing encodes it as `%25`, so every input has one
//! printed form and nothing typed is refused for it.

use std::{borrow::Cow, fmt};

/// Characters a reference's identity or revision may hold unencoded.
pub(crate) fn plain_in_reference(c: char) -> bool {
    !matches!(c, '%' | '@' | '#') && !c.is_whitespace() && !c.is_control()
}

/// Characters a revision may hold unencoded (an `@` inside it is plain).
pub(crate) fn plain_in_revision(c: char) -> bool {
    !matches!(c, '%' | '#') && !c.is_whitespace() && !c.is_control()
}

/// Characters a locator value may hold unencoded. Locators take no revision,
/// so `@` stays plain (`node_modules/@types`, `medium.com/@name`).
pub(crate) fn plain_in_locator(c: char) -> bool {
    !matches!(c, '%' | '#') && !c.is_whitespace() && !c.is_control()
}

/// RFC 3986 unreserved characters: the only ones a selector value keeps.
pub(crate) fn unreserved(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')
}

/// Characters a URL path segment keeps: unreserved, sub-delimiters and `:`.
/// `/`, `@`, `?`, `#` and `%` are encoded, so an identity is one segment and
/// a revision starts at the first literal `@`.
pub(crate) fn plain_in_path_segment(c: char) -> bool {
    unreserved(c)
        || matches!(
            c,
            '!' | '$' | '&' | '\'' | '(' | ')' | '*' | '+' | ',' | ';' | '=' | ':'
        )
}

pub(crate) fn encode(text: &str, plain: fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    write_encoded(&mut out, text, |_, c| !plain(c)).expect("writing to a String cannot fail");
    out
}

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
pub(crate) fn decode(text: &str) -> Result<String, NotUtf8> {
    decode_part(text).map(Cow::into_owned)
}

pub(crate) fn decode_part(text: &str) -> Result<Cow<'_, str>, NotUtf8> {
    // The UTF-8 offset refers to decoded bytes, not to the percent-escaped input.
    let Ok(part) = percent_encoding::percent_decode_str(text).decode_utf8() else {
        return Err(NotUtf8);
    };
    Ok(part)
}

/// Decoded percent escapes that do not form UTF-8 text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NotUtf8;
