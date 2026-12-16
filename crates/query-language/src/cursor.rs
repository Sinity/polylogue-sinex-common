//! Authenticated keyset continuations, with transport page size outside identity.
use crate::{
    Error, ErrorKind,
    identity::QueryId,
    time::{Clock, ClockWire, ResolvedTime},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, num::NonZeroUsize};

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PageRequest {
    pub page_size: NonZeroUsize,
    pub cursor: Option<SealedCursor>,
}

/// Context fixed on the first page. Products bind grants, schema/definition/ranking
/// versions and every read position here, and check their continued availability.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CursorContext<C = Clock> {
    pub query: QueryId,
    pub clock: C,
    pub resolved_times: Vec<ResolvedTime>,
    pub random_seed: u64,
    pub read_positions: BTreeMap<String, String>,
    pub versions: BTreeMap<String, String>,
}

/// The last row's explicit sort values, followed by its unique row identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderPosition {
    pub values: Vec<Value>,
    pub row_identity: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Continuation<C = Clock> {
    pub context: CursorContext<C>,
    pub after: OrderPosition,
}

/// Wire representation is opaque; consumers open it through the owning seal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct SealedCursor(String);
impl SealedCursor {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn from_wire(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

/// Caller-provided secret. No randomness, environment or I/O is read by this crate.
/// Authentication seals integrity; the payload is not encrypted.
pub struct CursorSeal {
    key: [u8; 32],
}

const QUERY_DOMAIN: &[u8] = b"query-language.cursor\0";
const WIRE_VERSION: u8 = 1;
const SIGNATURE_BYTES: usize = 32;
impl std::fmt::Debug for CursorSeal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CursorSeal { key: [redacted] }")
    }
}
impl CursorSeal {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key }
    }
    pub fn seal(&self, continuation: &Continuation) -> Result<SealedCursor, Error> {
        self.seal_in(QUERY_DOMAIN, continuation)
    }

    /// Seal a product's cursor. The domain is a fixed, NUL-terminated label
    /// identifying the payload type and its use.
    pub fn seal_in(
        &self,
        domain: &'static [u8],
        value: &impl Serialize,
    ) -> Result<SealedCursor, Error> {
        let payload = serde_json::to_vec(value)
            .map_err(|e| invalid(format!("cursor cannot be encoded: {e}")))?;
        let mut bytes = Vec::with_capacity(1 + payload.len() + SIGNATURE_BYTES);
        bytes.push(WIRE_VERSION);
        bytes.extend_from_slice(&payload);
        let signature = self.signature(domain, &bytes);
        bytes.extend_from_slice(signature.as_bytes());
        Ok(SealedCursor(hex::encode(&bytes)))
    }
    fn signature(&self, domain: &[u8], payload: &[u8]) -> blake3::Hash {
        let mut digest = blake3::Hasher::new_keyed(&self.key);
        digest.update(domain);
        digest.update(payload);
        digest.finalize()
    }
    /// Authenticate before decoding. The product's callback checks retained read
    /// positions and compatible versions against its own authoritative state.
    /// Zone resolution is supplied explicitly and runs only after authentication
    /// and query binding; the library never consults a global zone database.
    pub fn open(
        &self,
        cursor: &SealedCursor,
        query: QueryId,
        resolve_zone: impl FnOnce(&str) -> Result<jiff::tz::TimeZone, Error>,
        available: impl FnOnce(&CursorContext) -> bool,
    ) -> Result<Continuation, Error> {
        self.authenticate(cursor)?
            .bind(query, resolve_zone, available)
    }

    /// Authenticate the captured context before resolving a recorded query.
    /// This proves integrity only: no keyset position is exposed until `bind`
    /// checks the expected query and the product's current read authority.
    pub fn authenticate(&self, cursor: &SealedCursor) -> Result<AuthenticatedCursor, Error> {
        let record = self.open_in(QUERY_DOMAIN, cursor)?;
        Ok(AuthenticatedCursor { record })
    }

    /// Authenticate the domain and payload before decoding it. The owning
    /// product still checks that the decoded position belongs to this read.
    pub fn open_in<T: serde::de::DeserializeOwned>(
        &self,
        domain: &'static [u8],
        cursor: &SealedCursor,
    ) -> Result<T, Error> {
        // Never echo unauthenticated cursor characters or payload fields into diagnostics.
        let Ok(bytes) = hex::decode(cursor.as_str()) else {
            return Err(invalid("the cursor encoding is invalid"));
        };
        if bytes.len() <= SIGNATURE_BYTES {
            return Err(invalid("the cursor is incomplete"));
        }
        let (payload, supplied) = bytes.split_at(bytes.len() - SIGNATURE_BYTES);
        let expected = self.signature(domain, payload);
        let supplied: [u8; SIGNATURE_BYTES] = supplied.try_into().expect("split signature length");
        if expected != blake3::Hash::from(supplied) {
            return Err(invalid("the cursor seal is invalid"));
        }
        if payload[0] != WIRE_VERSION {
            return Err(invalid("the cursor version is unsupported"));
        }
        let Ok(value) = serde_json::from_slice(&payload[1..]) else {
            return Err(invalid("the cursor payload is invalid"));
        };
        Ok(value)
    }
}

/// A cursor whose seal checked out, not yet bound to the query it pages.
/// Products may inspect its recorded context to load an immutable run or pack;
/// that lookup must also validate the current request against its stored
/// executable representation. Authentication never supplies a grant.
#[derive(Debug)]
pub struct AuthenticatedCursor {
    record: Continuation<ClockWire>,
}
impl AuthenticatedCursor {
    pub fn context(&self) -> &CursorContext<ClockWire> {
        &self.record.context
    }

    /// Bind to the query established by the owning stored object, resolve its
    /// clock, and check current grants, versions and retained read positions.
    /// A product must not derive `query` solely from this capture itself.
    pub fn bind(
        self,
        query: QueryId,
        resolve_zone: impl FnOnce(&str) -> Result<jiff::tz::TimeZone, Error>,
        available: impl FnOnce(&CursorContext) -> bool,
    ) -> Result<Continuation, Error> {
        let record = self.record;
        if record.context.query != query {
            return Err(invalid("the cursor belongs to a different query"));
        }
        let zone = resolve_zone(&record.context.clock.day.zone)
            .map_err(|error| stale(format!("the cursor zone cannot be resolved: {error}")))?;
        let context = record.context;
        let continuation = Continuation {
            after: record.after,
            context: CursorContext {
                query: context.query,
                clock: context
                    .clock
                    .resolve(zone)
                    .map_err(|error| stale(format!("the cursor zone no longer agrees: {error}")))?,
                resolved_times: context.resolved_times,
                random_seed: context.random_seed,
                read_positions: context.read_positions,
                versions: context.versions,
            },
        };
        if !available(&continuation.context) {
            return Err(stale(
                "the cursor read position or query context is no longer available",
            ));
        }
        Ok(continuation)
    }
}
fn stale(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::StaleCursor, message, 0).hint("restart the query without its cursor")
}
fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidQuery, message, 0)
}
/// Unknown values sort last in either direction; row identity is always the
/// final ascending key. Products use this ordering when compiling keyset SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum Direction {
    Ascending,
    Descending,
}

pub fn compare_positions(
    left: &OrderPosition,
    right: &OrderPosition,
    directions: &[Direction],
) -> Result<std::cmp::Ordering, Error> {
    use std::cmp::Ordering;
    if left.values.len() != directions.len() || right.values.len() != directions.len() {
        return Err(invalid(
            "order position does not match the query's sort keys",
        ));
    }
    for ((left, right), direction) in left.values.iter().zip(&right.values).zip(directions) {
        if matches!(left, Value::Array(_) | Value::Object(_))
            || matches!(right, Value::Array(_) | Value::Object(_))
        {
            return Err(invalid("order keys require scalar values"));
        }
        let order = match (left, right) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            _ => {
                let order = match (left, right) {
                    (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
                    (Value::String(a), Value::String(b)) => a.cmp(b),
                    (Value::Number(a), Value::Number(b)) => {
                        crate::number::compare(&a.to_string(), &b.to_string())
                            .ok_or_else(|| invalid("order key is not a representable decimal"))?
                    }
                    _ => return Err(invalid("order keys require compatible scalar types")),
                };
                if *direction == Direction::Descending {
                    order.reverse()
                } else {
                    order
                }
            }
        };
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(left.row_identity.cmp(&right.row_identity))
}
