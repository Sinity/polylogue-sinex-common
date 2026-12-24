//! Structural forms for product-local references whose stored spellings are
//! independent of the global form.

use crate::escape;
use std::{borrow::Cow, collections::HashSet, fmt};

/// The local kind and its body. The catalog or product decides what the kind
/// names and therefore which shape to read.
pub fn split(text: &str) -> Option<(&str, &str)> {
    text.split_once(':')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Literal,
    Range,
    Ordinal,
    OrdinalPair,
    Key(KeySeparator),
    Revision,
    RevisionPart,
    Invocation,
    ResultRow,
    AbsoluteUrl,
    Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body<'a> {
    Literal(Cow<'a, str>),
    Range {
        first: Cow<'a, str>,
        last: Option<Cow<'a, str>>,
    },
    Ordinal {
        id: Cow<'a, str>,
        n: u64,
    },
    OrdinalPair {
        id: Cow<'a, str>,
        first: u64,
        second: u64,
    },
    Key {
        id: Cow<'a, str>,
        key: Cow<'a, str>,
        separator: KeySeparator,
    },
    Revision {
        root: Cow<'a, str>,
        revision: Option<Cow<'a, str>>,
        part: Option<u64>,
    },
    Invocation {
        key: Cow<'a, str>,
        parameters: Vec<(Cow<'a, str>, Cow<'a, str>)>,
    },
    ResultRow {
        id: Cow<'a, str>,
        row: Option<u64>,
    },
    Span {
        container: Cow<'a, str>,
        unit: TextUnit,
        start: u64,
        end: u64,
    },
}

/// What a text range counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TextUnit {
    /// UTF-8 bytes (`b=`).
    Bytes,
    /// Unicode code points (`c=`), as the W3C text position selector counts them.
    CodePoints,
    /// UTF-16 code units (`u16=`), as browser selections report them.
    Utf16,
}

impl serde::Serialize for TextUnit {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> serde::Deserialize<'de> for TextUnit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::from_name(&name)
            .ok_or_else(|| serde::de::Error::unknown_variant(&name, &["b", "c", "u16"]))
    }
}

impl TextUnit {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bytes => "b",
            Self::CodePoints => "c",
            Self::Utf16 => "u16",
        }
    }
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "b" => Some(Self::Bytes),
            "c" => Some(Self::CodePoints),
            "u16" => Some(Self::Utf16),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySeparator {
    Hash,
    At,
}

impl KeySeparator {
    fn char(self) -> char {
        match self {
            Self::Hash => '#',
            Self::At => '@',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("incomplete reference")]
    Incomplete,
    #[error("{0}")]
    Invalid(&'static str),
}

use Error::{Incomplete, Invalid};

fn part(text: &str) -> Result<Cow<'_, str>, Error> {
    nonempty(text)?;
    escape::decode(text).map_err(|escape::NotUtf8| Invalid("escapes do not decode to UTF-8 text"))
}

pub fn nonempty(text: &str) -> Result<&str, Error> {
    if text.is_empty() {
        Err(Incomplete)
    } else {
        Ok(text)
    }
}

fn number(text: &str) -> Result<u64, Error> {
    if text.is_empty()
        || !text.bytes().all(|byte| byte.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return Err(Invalid("expected a nonnegative integer"));
    }
    // The ASCII digit checks above leave only u64 overflow.
    let Ok(number) = text.parse() else {
        return Err(Invalid("integer is out of range"));
    };
    Ok(number)
}

fn ordinal_tail(text: &str) -> Option<(&str, &str)> {
    text.rsplit_once('#')
}

impl Form {
    pub fn parse(self, text: &str) -> Result<Body<'_>, Error> {
        Ok(match self {
            Self::Literal => Body::Literal(text.into()),
            Self::AbsoluteUrl => {
                let (scheme, _) = split(text).ok_or(Invalid("URL must be absolute"))?;
                if !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    || !scheme
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))
                {
                    return Err(Invalid("URL scheme is invalid"));
                }
                Body::Literal(text.into())
            }
            Self::Range => {
                let (first, last) = text
                    .split_once("..")
                    .map_or((text, None), |(first, last)| (first, Some(last)));
                Body::Range {
                    first: part(first)?,
                    last: last.map(part).transpose()?,
                }
            }
            Self::Ordinal => {
                let (id, n) = ordinal_tail(text).ok_or(Incomplete)?;
                Body::Ordinal {
                    id: id.into(),
                    n: number(n)?,
                }
            }
            Self::OrdinalPair => {
                let (id, tail) = ordinal_tail(text).ok_or(Incomplete)?;
                let (first, second) = match tail.split_once('.') {
                    Some((a, b)) => (number(a)?, number(b)?),
                    None => (number(tail)?, 0),
                };
                Body::OrdinalPair {
                    id: id.into(),
                    first,
                    second,
                }
            }
            Self::Key(separator) => {
                let (id, key) = text.split_once(separator.char()).ok_or(Incomplete)?;
                Body::Key {
                    id: part(id)?,
                    key: nonempty(key)?.into(),
                    separator,
                }
            }
            Self::Revision | Self::RevisionPart => {
                let (head, part_number) = if self == Self::RevisionPart {
                    match text.split_once('#') {
                        Some((head, n)) => (head, Some(number(n)?)),
                        None => (text, None),
                    }
                } else {
                    (text, None)
                };
                let (root, revision) = match head.split_once('@') {
                    Some((root, revision)) => (part(root)?, Some(part(revision)?)),
                    None => (part(head)?, None),
                };
                Body::Revision {
                    root,
                    revision,
                    part: part_number,
                }
            }
            Self::Invocation => {
                let Some((key, parameters)) = text.split_once('(') else {
                    return Ok(Body::Invocation {
                        key: part(text)?,
                        parameters: Vec::new(),
                    });
                };
                let parameters = parameters
                    .strip_suffix(')')
                    .ok_or(Invalid("query parameters need a closing parenthesis"))?;
                if parameters.is_empty() {
                    return Err(Invalid("query parameter list is empty"));
                }
                let mut names = HashSet::new();
                let parameters = parameters
                    .split(',')
                    .map(|arg| {
                        let (name, value) = arg
                            .split_once('=')
                            .ok_or(Invalid("query parameter needs a name and value"))?;
                        let name = part(name)?;
                        if !names.insert(name.clone()) {
                            return Err(Invalid("query parameter is repeated"));
                        }
                        Ok((name, part(value)?))
                    })
                    .collect::<Result<_, _>>()?;
                Body::Invocation {
                    key: part(key)?,
                    parameters,
                }
            }
            Self::ResultRow => {
                let (id, row) = match text.split_once('#') {
                    Some((id, row)) => (id, Some(number(row)?)),
                    None => (text, None),
                };
                Body::ResultRow { id: part(id)?, row }
            }
            Self::Span => {
                let (container, range) = ordinal_tail(text).ok_or(Incomplete)?;
                let (unit, range) = range.split_once('=').ok_or(Incomplete)?;
                let unit = TextUnit::from_name(unit).ok_or(Invalid("unknown span unit"))?;
                let (start, end) = range.split_once('-').ok_or(Incomplete)?;
                let (start, end) = (number(start)?, number(end)?);
                if start > end {
                    return Err(Invalid("span end precedes its start"));
                }
                Body::Span {
                    container: container.into(),
                    unit,
                    start,
                    end,
                }
            }
        })
    }
}

fn escaped(f: &mut fmt::Formatter<'_>, text: &str, reserved: &str) -> fmt::Result {
    escape::write_encoded(f, text, |tail, c| {
        reserved.contains(c) || (c == '%' && escape::starts_escape(tail.as_bytes()))
    })
}

fn range_id(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    escape::write_encoded(f, text, |tail, c| {
        (c == '.' && (tail.len() == 1 || tail.starts_with("..")))
            || (c == '%' && escape::starts_escape(tail.as_bytes()))
    })
}

impl fmt::Display for Body<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(text) => f.write_str(text),
            Self::Range { first, last } => {
                range_id(f, first)?;
                if let Some(last) = last {
                    f.write_str("..")?;
                    range_id(f, last)?;
                }
                Ok(())
            }
            Self::Ordinal { id, n } => write!(f, "{id}#{n}"),
            Self::OrdinalPair { id, first, second } => {
                write!(f, "{id}#{first}")?;
                if *second != 0 {
                    write!(f, ".{second}")?;
                }
                Ok(())
            }
            Self::Key { id, key, separator } => {
                let reserved = match separator {
                    KeySeparator::Hash => "#",
                    KeySeparator::At => "@#",
                };
                escaped(f, id, reserved)?;
                write!(f, "{}{key}", separator.char())
            }
            Self::Revision {
                root,
                revision,
                part,
            } => {
                escaped(f, root, "@#")?;
                if let Some(revision) = revision {
                    f.write_str("@")?;
                    escaped(f, revision, "#")?;
                }
                if let Some(n) = part {
                    write!(f, "#{n}")?;
                }
                Ok(())
            }
            Self::Invocation { key, parameters } => {
                escaped(f, key, "(")?;
                if !parameters.is_empty() {
                    f.write_str("(")?;
                    for (index, (name, value)) in parameters.iter().enumerate() {
                        if index > 0 {
                            f.write_str(",")?;
                        }
                        escaped(f, name, "=,")?;
                        f.write_str("=")?;
                        escaped(f, value, ",")?;
                    }
                    f.write_str(")")?;
                }
                Ok(())
            }
            Self::ResultRow { id, row } => {
                escaped(f, id, "#")?;
                if let Some(n) = row {
                    write!(f, "#{n}")?;
                }
                Ok(())
            }
            Self::Span {
                container,
                unit,
                start,
                end,
            } => {
                write!(f, "{container}#{}={start}-{end}", unit.name())
            }
        }
    }
}

/// Print a kind and its local body without normalizing its identity.
pub fn written<'a>(kind: &'a str, body: Body<'a>) -> impl fmt::Display + 'a {
    struct Written<'a>(&'a str, Body<'a>);
    impl fmt::Display for Written<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}:{}", self.0, self.1)
        }
    }
    Written(kind, body)
}
