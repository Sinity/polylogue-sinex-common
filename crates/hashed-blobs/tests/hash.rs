use hashed_blobs::{Hash, InvalidHash};

#[test]
fn a_hash_parses_from_its_displayed_form() {
    let hash = Hash::of(b"synthetic content");
    let text = hash.to_string();
    assert!(text.starts_with("blake3:"));
    assert_eq!(
        text,
        format!("blake3:{}", blake3::hash(b"synthetic content"))
    );
    assert_eq!(text.parse::<Hash>(), Ok(hash));
}

#[test]
fn only_the_canonical_form_parses() {
    let hex = Hash::of(b"x").hex();
    for text in [
        hex.clone(),
        format!("blake3:{}", hex.to_uppercase()),
        format!("blake3:{}", &hex[..63]),
        format!("blake3:{hex}0"),
        format!("blake3:{}g", &hex[..63]),
        format!("sha256:{hex}"),
        "blake3:".to_owned(),
    ] {
        assert_eq!(
            text.parse::<Hash>(),
            Err(InvalidHash(text.clone())),
            "{text}"
        );
    }
}
