use proptest::prelude::*;
use query_language::{
    ErrorKind,
    cursor::*,
    identity::QueryId,
    time::{Clock, DaySetting},
};
use std::{collections::BTreeMap, num::NonZeroUsize};

fn resolve_zone(name: &str) -> Result<jiff::tz::TimeZone, query_language::Error> {
    jiff::tz::TimeZone::get(name)
        .map_err(|error| query_language::Error::new(ErrorKind::BadValue, error.to_string(), 0))
}
fn continuation() -> Continuation {
    Continuation {
        context: CursorContext {
            query: QueryId([8; 32]),
            clock: Clock::new(
                "2026-03-29T00:00:00Z".parse().unwrap(),
                DaySetting::new(
                    jiff::tz::TimeZone::get("Europe/Warsaw").unwrap(),
                    jiff::civil::time(4, 0, 0, 0),
                )
                .unwrap(),
            ),
            resolved_times: vec![],
            random_seed: 47,
            read_positions: BTreeMap::from([("sx".into(), "commit:43".into())]),
            versions: BTreeMap::from([("grants".into(), "v3".into())]),
        },
        after: OrderPosition {
            values: vec![serde_json::json!(12), serde_json::Value::Null],
            row_identity: "row-c".into(),
        },
    }
}

#[test]
fn cursor_refusals() {
    let seal = CursorSeal::new([3; 32]);
    let data = continuation();
    let cursor = seal.seal(&data).unwrap();
    let opened = seal
        .open(&cursor, data.context.query, resolve_zone, |context| {
            context.read_positions["sx"] == "commit:43"
        })
        .unwrap();
    assert_eq!(opened.after, data.after);
    assert_eq!(opened.context.clock, data.context.clock);
    assert_eq!(opened.context.random_seed, 47);
    assert_eq!(
        seal.open(&cursor, QueryId([9; 32]), resolve_zone, |_| true)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidQuery
    );
    assert_eq!(
        seal.open(&cursor, data.context.query, resolve_zone, |_| false)
            .unwrap_err()
            .kind,
        ErrorKind::StaleCursor
    );
    assert_eq!(
        CursorSeal::new([4; 32])
            .open(&cursor, data.context.query, resolve_zone, |_| true)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidQuery
    );
    let mut changed = cursor.as_str().as_bytes().to_vec();
    changed[10] = if changed[10] == b'0' { b'1' } else { b'0' };
    let changed = SealedCursor::from_wire(String::from_utf8(changed).unwrap());
    assert_eq!(
        seal.open(
            &changed,
            data.context.query,
            |_| panic!("unverified zone reached resolver"),
            |_| panic!("unverified payload reached authority")
        )
        .unwrap_err()
        .kind,
        ErrorKind::InvalidQuery
    );
}

#[test]
fn a_cursor_is_lowercase_hex_and_reads_either_case() {
    let seal = CursorSeal::new([3; 32]);
    let data = continuation();
    let cursor = seal.seal(&data).unwrap();
    assert!(
        cursor
            .as_str()
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    // The first byte is the format version, 1.
    assert!(cursor.as_str().starts_with("01"));
    let upper = SealedCursor::from_wire(cursor.as_str().to_uppercase());
    assert_eq!(
        seal.open(&upper, data.context.query, resolve_zone, |_| true)
            .unwrap()
            .after,
        data.after
    );
    for malformed in [
        format!("{}0", cursor.as_str()),
        format!("{}zz", cursor.as_str()),
        cursor.as_str().replacen('0', "g", 1),
    ] {
        let error = seal
            .open(
                &SealedCursor::from_wire(malformed),
                data.context.query,
                resolve_zone,
                |_| true,
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidQuery);
        assert_eq!(error.message, "the cursor encoding is invalid");
    }
}

#[test]
fn page_is_not_the_answer_context() {
    let seal = CursorSeal::new([3; 32]);
    let data = continuation();
    let cursor = seal.seal(&data).unwrap();
    for size in [1, 2, 50, usize::MAX] {
        let request = PageRequest {
            page_size: NonZeroUsize::new(size).unwrap(),
            cursor: Some(cursor.clone()),
        };
        let context = seal
            .open(
                request.cursor.as_ref().unwrap(),
                data.context.query,
                resolve_zone,
                |_| true,
            )
            .unwrap();
        assert_eq!(context.context.query, data.context.query);
        assert_eq!(context.after, data.after);
    }
}

#[test]
fn a_product_cursor_only_opens_in_its_own_domain() {
    const READING: &[u8] = b"example.reading\0";
    const ATTACHMENT: &[u8] = b"example.attachment\0";
    let seal = CursorSeal::new([3; 32]);
    let position = OrderPosition {
        values: vec![12.into()],
        row_identity: "row-c".into(),
    };
    let cursor = seal.seal_in(READING, &position).unwrap();
    assert_eq!(
        seal.open_in::<OrderPosition>(READING, &cursor).unwrap(),
        position
    );
    assert_eq!(
        seal.open_in::<OrderPosition>(ATTACHMENT, &cursor)
            .unwrap_err()
            .message,
        "the cursor seal is invalid"
    );
    assert_eq!(
        seal.authenticate(&cursor).unwrap_err().message,
        "the cursor seal is invalid"
    );
}

proptest! {
    #[test]
    fn cursor_serialization_preserves_every_order_value(identity in ".*", values in prop::collection::vec(any::<i64>(),0..40), seed in any::<u64>()) {
        let mut data=continuation(); data.after.row_identity=identity;
        data.after.values=values.into_iter().map(serde_json::Value::from).collect(); data.context.random_seed=seed;
        let seal=CursorSeal::new([3;32]); let cursor=seal.seal(&data).unwrap();
        let decoded=seal.open(&cursor,data.context.query, resolve_zone, |_|true).unwrap();
        prop_assert_eq!(decoded.after,data.after);prop_assert_eq!(decoded.context.random_seed,seed);
    }
    #[test]
    fn arbitrary_cursor_bytes_never_panic(text in ".*") {
        // Any authenticated result or refusal is valid. A panic on hostile input is not.
        CursorSeal::new([3;32]).open(&SealedCursor::from_wire(text),QueryId([0;32]), resolve_zone, |_|true).ok();
    }
}

#[test]
fn cursor_keeps_rows_after_boundary_row_is_removed_and_new_rows_arrive() {
    use std::cmp::Ordering;
    let position = |key, id: &str| OrderPosition {
        values: vec![serde_json::json!(key)],
        row_identity: id.into(),
    };
    let first = [
        position(1, "a"),
        position(2, "b"),
        position(3, "c"),
        position(4, "d"),
    ];
    let after = first[1].clone();
    // The last row of page one is deleted. One row is inserted before the
    // boundary and one after it; unchanged rows c and d must still appear once.
    let mut changed = vec![
        position(1, "a"),
        position(1, "new-before"),
        position(3, "c"),
        position(3, "new-after"),
        position(4, "d"),
    ];
    changed.reverse();
    let directions = [Direction::Ascending];
    changed.retain(|p| compare_positions(p, &after, &directions).unwrap() == Ordering::Greater);
    changed.sort_by(|a, b| compare_positions(a, b, &directions).unwrap());
    assert_eq!(
        changed
            .iter()
            .map(|p| p.row_identity.as_str())
            .collect::<Vec<_>>(),
        vec!["c", "new-after", "d"]
    );
    assert_eq!(
        changed
            .iter()
            .filter(|p| ["c", "d"].contains(&p.row_identity.as_str()))
            .count(),
        2
    );
}

#[test]
fn keyset_unknowns_are_last_in_both_directions_and_numbers_remain_exact() {
    use std::cmp::Ordering;
    let position = |value| OrderPosition {
        values: vec![value],
        row_identity: "a".into(),
    };
    let unknown = position(serde_json::Value::Null);
    let small = position(serde_json::json!(9_007_199_254_740_992u64));
    let large = position(serde_json::json!(9_007_199_254_740_993u64));
    assert_eq!(
        compare_positions(&small, &large, &[Direction::Ascending]).unwrap(),
        Ordering::Less
    );
    assert_eq!(
        compare_positions(&small, &large, &[Direction::Descending]).unwrap(),
        Ordering::Greater
    );
    for direction in [Direction::Ascending, Direction::Descending] {
        assert_eq!(
            compare_positions(&unknown, &small, &[direction]).unwrap(),
            Ordering::Greater
        );
    }
    assert_eq!(
        compare_positions(
            &position(serde_json::json!(-0.5)),
            &position(serde_json::json!(-0.05)),
            &[Direction::Ascending]
        )
        .unwrap(),
        Ordering::Less
    );
    let mut tied = large.clone();
    tied.row_identity = "b".into();
    assert_eq!(
        compare_positions(&large, &tied, &[Direction::Descending]).unwrap(),
        Ordering::Less
    );
}

proptest! {
    #[test]
    fn decimal_key_order_agrees_with_independent_integer_order(a in any::<i64>(),b in any::<i64>()) {
        let position=|value|OrderPosition{values:vec![serde_json::json!(value)],row_identity:String::new()};
        prop_assert_eq!(compare_positions(&position(a),&position(b),&[Direction::Ascending]).unwrap(),a.cmp(&b));
    }
}

#[test]
fn composite_order_keys_refuse_even_when_the_other_key_is_unknown() {
    let key = |value| OrderPosition {
        values: vec![value],
        row_identity: "a".into(),
    };
    assert!(
        compare_positions(
            &key(serde_json::Value::Null),
            &key(serde_json::json!({"x":1})),
            &[Direction::Ascending]
        )
        .is_err()
    );
}

#[test]
fn cursor_zone_resolution_is_explicit_and_mismatches_are_stale() {
    let seal = CursorSeal::new([3; 32]);
    let data = continuation();
    let token = seal.seal(&data).unwrap();
    let error = seal
        .open(
            &token,
            data.context.query,
            |name| {
                assert_eq!(name, "Europe/Warsaw");
                Ok(jiff::tz::TimeZone::get("America/New_York").unwrap())
            },
            |_| true,
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::StaleCursor);
    let error = seal
        .open(
            &token,
            data.context.query,
            |_| {
                Err(query_language::Error::new(
                    ErrorKind::BadValue,
                    "zone no longer retained",
                    0,
                ))
            },
            |_| true,
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::StaleCursor);
    let error = seal
        .open(
            &token,
            QueryId([0; 32]),
            |_| panic!("another query reached zone resolution"),
            |_| true,
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidQuery);
}

#[test]
fn authenticated_captured_context_still_requires_question_and_read_authority() {
    let seal = CursorSeal::new([3; 32]);
    let data = continuation();
    let cursor = seal.seal(&data).unwrap();
    let authenticated = seal.authenticate(&cursor).unwrap();
    assert_eq!(authenticated.context().versions["grants"], "v3");
    assert_eq!(authenticated.context().read_positions["sx"], "commit:43");
    assert_eq!(
        authenticated
            .bind(
                QueryId([9; 32]),
                |_| panic!("a different query reached zone resolution"),
                |_| panic!("a different query reached read authority"),
            )
            .unwrap_err()
            .kind,
        ErrorKind::InvalidQuery
    );
    let refused = seal
        .authenticate(&cursor)
        .unwrap()
        .bind(data.context.query, resolve_zone, |context| {
            context.versions["grants"] == "revoked"
        })
        .unwrap_err();
    assert_eq!(refused.kind, ErrorKind::StaleCursor);
    let opened = seal
        .authenticate(&cursor)
        .unwrap()
        .bind(data.context.query, resolve_zone, |context| {
            context.versions["grants"] == "v3" && context.read_positions["sx"] == "commit:43"
        })
        .unwrap();
    assert_eq!(opened.after, data.after);
    assert_eq!(opened.context.clock, data.context.clock);
}
