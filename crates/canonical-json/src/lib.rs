//! The one JSON encoding that identity hashes read: a domain tag, one zero
//! byte, then the value with sorted object keys and numbers as it holds them.
//! The order a build's maps keep does not change the bytes; how it parses
//! numbers can. The crate's README states the whole encoding and that
//! difference between the products.

mod serializer;

use serde::Serialize;

pub use serializer::Error;

/// The tag, a zero byte, then the value's canonical JSON.
///
/// The tag names what kind of identity the bytes are for, such as
/// `polylogue-message`. It must not contain a zero byte.
pub fn canonical_bytes<T: Serialize + ?Sized>(tag: &str, value: &T) -> Result<Vec<u8>, Error> {
    debug_assert!(!tag.contains('\0'), "an identity tag has no zero byte");
    let mut out = Vec::with_capacity(tag.len() + 64);
    out.extend_from_slice(tag.as_bytes());
    out.push(0);
    serializer::write(&mut out, value)?;
    Ok(out)
}

/// BLAKE3 of [`canonical_bytes`].
pub fn canonical_hash<T: Serialize + ?Sized>(tag: &str, value: &T) -> Result<blake3::Hash, Error> {
    Ok(blake3::hash(&canonical_bytes(tag, value)?))
}

/// The value's canonical JSON with no tag.
///
/// Only for an identity whose bytes are already cited by stored records and
/// were defined without a tag; every new identity uses [`canonical_bytes`].
pub fn canonical_json<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    serializer::write(&mut out, value)?;
    Ok(out)
}
