//! Integration tests for this crate, built as one binary.

mod chunking;
mod hash;
mod prepared;
mod reading;
mod scan_io;
mod segments;

/// A sealed blob's name as the README states it: BLAKE3 of the content keyed
/// by HKDF-SHA256 of the data key with the `hashed-blobs name v1` context.
fn sealed_name(key: &hashed_blobs::DataKey, bytes: &[u8]) -> hashed_blobs::Hash {
    let mut naming_key = [0; 32];
    hkdf::Hkdf::<sha2::Sha256>::new(None, &key.key)
        .expand(b"hashed-blobs name v1", &mut naming_key)
        .unwrap();
    hashed_blobs::Hash(*blake3::keyed_hash(&naming_key, bytes).as_bytes())
}
