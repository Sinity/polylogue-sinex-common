//! canonical-json as Sinex builds it: serde_json without
//! `arbitrary_precision`, so a parsed number is held as an integer or an
//! `f64` and its spelling is gone before any hash sees it.
use canonical_json::{canonical_hash, canonical_json};
use serde_json::Value;

/// Whether this build's serde_json is plain. `CANONICAL_JSON_PLAIN=1`, set by
/// the step that builds this package alone, makes a unified build an error
/// instead of a reason to stand down.
fn plain() -> bool {
    let plain = serde_json::from_str::<Value>("1.50").unwrap() == serde_json::json!(1.5);
    if std::env::var_os("CANONICAL_JSON_PLAIN").is_some() {
        assert!(plain, "serde_json was built with arbitrary_precision");
    }
    plain
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn number_spelling_is_lost_before_the_hash() {
    if !plain() {
        return;
    }
    assert_eq!(
        canonical_hash("t", &parsed(r#"{"n": 1.50}"#)).unwrap(),
        canonical_hash("t", &parsed(r#"{"n": 1.5}"#)).unwrap()
    );
    assert_eq!(
        canonical_json(&parsed("[1.50, 10.0, 1e2, -0]")).unwrap(),
        b"[1.5,10.0,100.0,-0.0]"
    );
    // A typed float and the same number parsed give the same bytes.
    assert_eq!(
        canonical_json(&1.5f64).unwrap(),
        canonical_json(&parsed("1.50")).unwrap()
    );
}

#[test]
fn integers_beyond_u64_become_floats() {
    if !plain() {
        return;
    }
    assert_eq!(
        canonical_json(&parsed("18446744073709551615")).unwrap(),
        b"18446744073709551615"
    );
    assert_eq!(
        canonical_json(&parsed("18446744073709551616")).unwrap(),
        b"1.8446744073709552e+19"
    );
}

#[test]
fn an_f32_keeps_its_spelling_except_in_a_value_form() {
    if !plain() {
        return;
    }
    struct Keyed(f32);
    impl serde::Serialize for Keyed {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry(&self.0, &self.0)?;
            map.end()
        }
    }
    assert_eq!(canonical_json(&0.1f32).unwrap(), b"0.1");
    assert_eq!(canonical_json(&Keyed(0.1)).unwrap(), br#"{"0.1":0.1}"#);
    // Without arbitrary_precision a `Value` holds the f32 as the f64 it
    // widens to, so its value form is spelled longer.
    assert_eq!(
        canonical_json(&serde_json::to_value(0.1f32).unwrap()).unwrap(),
        b"0.10000000149011612"
    );
}

#[test]
fn duplicate_keys_are_refused() {
    if !plain() {
        return;
    }
    #[derive(serde::Serialize)]
    struct Flattened {
        a: u8,
        #[serde(flatten)]
        extra: std::collections::BTreeMap<String, u8>,
    }
    let clash = Flattened {
        a: 1,
        extra: [("a".to_owned(), 2)].into(),
    };
    assert!(canonical_json(&clash).is_err());
}
