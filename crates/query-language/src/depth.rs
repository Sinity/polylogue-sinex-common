//! A query nests as deeply as its text does: `NOT NOT … x`, `(a OR (b OR …))`
//! and `1 + 1 + …` each add a level for a few bytes. Code that recurses over
//! the tree runs its next level through [`deeper`], which moves onto a fresh
//! stack segment when the current one runs low, so nesting is bounded by
//! memory rather than by the thread's stack size.

/// Stack that must remain before a level runs on the current segment.
const RED_ZONE: usize = 256 * 1024;
/// Size of each new segment.
const SEGMENT: usize = 4 * 1024 * 1024;

/// Runs one level of a recursion over a query, growing the stack first if
/// fewer than [`RED_ZONE`] bytes remain.
#[inline]
pub fn deeper<R>(level: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(RED_ZONE, SEGMENT, level)
}

/// The identity normal form is a JSON tree as deep as the query, and
/// serde_json walks a `Value` recursively when it copies, compares,
/// serializes or drops it. These do the same one level at a time through
/// [`deeper`]; callers holding a deep normal form use them instead.
pub mod json {
    use super::deeper;
    use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
    use serde_json::Value;

    pub fn clone(value: &Value) -> Value {
        deeper(|| match value {
            Value::Array(values) => Value::Array(values.iter().map(clone).collect()),
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), clone(value)))
                    .collect(),
            ),
            scalar => scalar.clone(),
        })
    }

    pub fn equal(left: &Value, right: &Value) -> bool {
        deeper(|| match (left, right) {
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
            }
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(key, a)| b.get(key).is_some_and(|b| equal(a, b)))
            }
            (Value::Array(_) | Value::Object(_), _) | (_, Value::Array(_) | Value::Object(_)) => {
                false
            }
            (a, b) => a == b,
        })
    }

    pub fn drop(value: Value) {
        deeper(move || match value {
            Value::Array(values) => values.into_iter().for_each(drop),
            Value::Object(fields) => fields.into_iter().for_each(|(_, value)| drop(value)),
            _ => {}
        })
    }

    /// Serializes like the `Value` it borrows, one level at a time.
    pub struct Deep<'a>(pub &'a Value);

    impl Serialize for Deep<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            deeper(|| match self.0 {
                Value::Array(values) => {
                    let mut out = serializer.serialize_seq(Some(values.len()))?;
                    for value in values {
                        out.serialize_element(&Deep(value))?;
                    }
                    out.end()
                }
                Value::Object(fields) => {
                    let mut out = serializer.serialize_map(Some(fields.len()))?;
                    for (key, value) in fields {
                        out.serialize_entry(key, &Deep(value))?;
                    }
                    out.end()
                }
                scalar => scalar.serialize(serializer),
            })
        }
    }
}

/// Owned JSON identity. Keep the recursive operations guarded even on error
/// returns, when a partially processed question falls out of scope.
pub struct NormalForm(pub serde_json::Value);

impl std::ops::Deref for NormalForm {
    type Target = serde_json::Value;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Drop for NormalForm {
    fn drop(&mut self) {
        json::drop(self.0.take());
    }
}
impl Clone for NormalForm {
    fn clone(&self) -> Self {
        Self(json::clone(self))
    }
}
impl PartialEq for NormalForm {
    fn eq(&self, other: &Self) -> bool {
        json::equal(self, other)
    }
}
impl serde::Serialize for NormalForm {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        json::Deep(self).serialize(serializer)
    }
}
impl std::fmt::Debug for NormalForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match serde_json::to_string(self) {
            Ok(text) => f.write_str(&text),
            Err(error) => write!(f, "NormalForm({error})"),
        }
    }
}

/// Serde buffers internally tagged enums before dispatching to an AST
/// variant. Those frames are outside our recursive visitors. Size their
/// stack from JSON nesting, ignoring strings and escapes. A flat array
/// needs the same space regardless of its length.
pub fn decode<T: serde::de::DeserializeOwned + Send>(bytes: &[u8]) -> serde_json::Result<T> {
    let (mut depth, mut peak) = (0usize, 0usize);
    let (mut quoted, mut escape) = (false, false);
    for &byte in bytes {
        match byte {
            _ if escape => escape = false,
            b'\\' if quoted => escape = true,
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => {
                depth += 1;
                peak = peak.max(depth);
            }
            b'}' | b']' if !quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let read = || {
        let mut reader = serde_json::Deserializer::from_slice(bytes);
        reader.disable_recursion_limit();
        let value = T::deserialize(&mut reader)?;
        reader.end()?;
        Ok(value)
    };
    let stack = RED_ZONE.saturating_add(peak.saturating_mul(64 * 1024));
    if stack <= SEGMENT {
        return stacker::maybe_grow(stack, SEGMENT, read);
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(scope, read)
            .map_err(serde_json::Error::io)?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}
