use command_surface::*;
use proptest::prelude::*;
use serde_json::{Value, json};

proptest! {
    #[test]
    fn failure_suggestion_preserves_its_wire_value(text in ".*"){
        let request=RunnableRequest::new("read",json!({"text":text}),"r-1");
        for suggestion in [Suggestion::Request(request.clone()),Suggestion::Query(text.clone())]{
            let failure=Failure::new(FailureKind::BadValue,"invalid synthetic value").with_suggestion(suggestion.clone());
            let value=serde_json::to_value(&failure).unwrap();
            prop_assert_eq!(serde_json::from_value::<Suggestion>(value["suggestion"].clone()).unwrap(),suggestion);
            prop_assert_eq!(serde_json::from_value::<Failure>(value).unwrap(),failure);
        }
    }
    #[test]
    fn failure_candidates_survive_the_wire_in_order(candidates in proptest::collection::vec(".*", 0..4)){
        let failure=Failure::new(FailureKind::Ambiguous,"synthetic name is ambiguous").with_candidates(candidates.clone());
        let value=serde_json::to_value(Answer::<Value>::error(failure.clone())).unwrap();
        prop_assert_eq!(value["error"].get("candidates").is_some(),!candidates.is_empty());
        let answer=serde_json::from_value::<Answer<Value>>(value).unwrap();
        let error=answer.failure().expect("error answer");
        prop_assert_eq!(error.candidates(),candidates.as_slice());
        prop_assert_eq!(error,&failure);
    }
    #[test]
    fn envelope_serialization_preserves_unicode_and_identity(text in ".*",id in ".+"){
        let request=RunnableRequest{operation:"read".into(),arguments:json!({"text":text}),request_id:id,deadline:Deadline::None,budget_tokens: command_surface::TokenBudget::Tokens(4000),cursor:Some("c-1".into()),fresh:true,format:Format::Json};
        let bytes=serde_json::to_vec(&request).unwrap();prop_assert_eq!(serde_json::from_slice::<RunnableRequest>(&bytes).unwrap(),request);
        let answer=Answer::ok(json!({"text":text}));let bytes=serde_json::to_vec(&answer).unwrap();prop_assert_eq!(serde_json::from_slice::<Answer<Value>>(&bytes).unwrap(),answer);
    }
    #[test]
    fn sse_roundtrip_at_every_byte_boundary(text in ".*",chunk in 1usize..32){
        let value=json!({"text":text});let event=SseEvent::json("generation:position","replace",&value).unwrap();let encoded=event.encode().unwrap();
        let mut decoder=SseDecoder::new();let mut decoded=vec![];for bytes in encoded.as_bytes().chunks(chunk){decoded.extend(decoder.push(bytes).unwrap());}
        prop_assert_eq!(decoded.len(),1);prop_assert_eq!(serde_json::from_str::<Value>(&decoded[0].data).unwrap(),value);prop_assert_eq!(decoded[0].id.as_deref(),Some("generation:position"));
    }
}
#[test]
fn null_deadline_lifts_while_missing_uses_class() {
    let base = json!({"operation":"read","arguments":{},"request_id":"r"});
    let missing: RunnableRequest = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(missing.deadline, Deadline::Default);
    let mut null = base;
    null["deadline"] = Value::Null;
    assert_eq!(
        serde_json::from_value::<RunnableRequest>(null)
            .unwrap()
            .deadline,
        Deadline::None
    );
    assert!(
        serde_json::from_value::<RunnableRequest>(
            json!({"operation":"read","arguments":{},"request_id":"r","deadline":-1})
        )
        .is_err()
    );
    assert!(
        serde_json::to_value(missing)
            .unwrap()
            .get("deadline")
            .is_none()
    );
}
// README, "One answer contract": an error carries a value only as what
// completed before a failure that came partway.
#[test]
fn an_error_after_completed_work_carries_it_beside_the_failure() {
    let refused = Failure::new(FailureKind::Refused, "the second step was refused");
    let answer = Answer::error_after(json!({"steps": ["tagged"]}), refused.clone());
    assert!(answer.is_error());
    assert_eq!(answer.outcome.name(), "error");
    assert_eq!(answer.failure(), Some(&refused));
    assert_eq!(answer.value(), Some(&json!({"steps": ["tagged"]})));
    assert_eq!(answer.exit_code(), FailureKind::Refused.exit_code());
    assert_eq!(answer.http_status(), FailureKind::Refused.http_status());
    let wire = serde_json::to_value(&answer).unwrap();
    assert_eq!(wire["outcome"], "error");
    assert_eq!(wire["value"], json!({"steps": ["tagged"]}));
    assert_eq!(wire["error"]["message"], "the second step was refused");
    assert_eq!(
        serde_json::from_value::<Answer<Value>>(wire.clone()).unwrap(),
        answer
    );
    // The typed value is mapped like any other, and the failure kept.
    let counted = answer
        .clone()
        .map(|value| value["steps"].as_array().unwrap().len());
    assert_eq!(
        counted.outcome,
        Outcome::ErrorAfter {
            value: 1,
            error: refused.clone()
        }
    );
    // A plain error has no value on the wire and reads back as one.
    let plain = Answer::<Value>::error(refused.clone());
    let plain_wire = serde_json::to_value(&plain).unwrap();
    assert!(plain_wire.get("value").is_none());
    assert_eq!(
        serde_json::from_value::<Answer<Value>>(plain_wire)
            .unwrap()
            .outcome,
        Outcome::Error(refused)
    );
    // Only a degraded answer names missing parts.
    let mut with_missing = wire;
    with_missing["missing"] = json!(["index"]);
    assert!(serde_json::from_value::<Answer<Value>>(with_missing).is_err());
}
#[test]
fn resume_from_last_event_id_or_reload() {
    let mut log = EventLog::new("g:1");
    let positions: Vec<_> = (0..4).map(|n| Position::new("g:1", n)).collect();
    for position in &positions {
        log.append(CommittedEvent {
            position: position.clone(),
            event: "append".into(),
            value: position.counter.to_string(),
        })
        .unwrap();
    }
    let Resume::Events(events) = log.resume(Some(&positions[1].event_id())) else {
        panic!()
    };
    assert_eq!(
        events.iter().map(|e| &e.value).collect::<Vec<_>>(),
        vec!["2", "3"]
    );
    log.retain_after(&positions[2]).unwrap();
    assert!(matches!(
        log.resume(Some(&positions[1].event_id())),
        Resume::Reload { .. }
    ));
    let Resume::Events(events) = log.resume(Some(&positions[2].event_id())) else {
        panic!()
    };
    assert_eq!(events.len(), 1);
    let old = Position::new("old", 3);
    assert_eq!(positions[2].event_id(), "g:1:2");
    assert_eq!(Position::parse("g:1:2").unwrap(), positions[2]);
    assert!(Position::parse("g1").is_err());
    assert_eq!(positions[2].is_after(&positions[1]), Some(true));
    assert_eq!(old.is_after(&positions[1]), None);
    assert!(
        log.resume(Some(&old.event_id()))
            .encode()
            .unwrap()
            .starts_with("event: reload\n")
    );
    assert!(SseEvent::json("id\ninjection", "message", &0).is_err());
}
#[test]
fn sse_comments_multiline_crlf_and_persistent_ids() {
    let mut decoder = SseDecoder::new();
    let events = decoder
        .push(b":keep alive\r\nid: 3\r\ndata: a\r\ndata: b\r\n\r\ndata: c\n\n")
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].data, "a\nb");
    assert_eq!(events[1].id.as_deref(), Some("3"));
}
#[test]
fn unmeasured_never_zero_and_measurement_reuse_needs_same_key() {
    let ratio = Measurement::ratio("coverage", 0, 0);
    assert_eq!(ratio.value(), None);
    assert_eq!(ratio.state(), MeasurementState::NotMeasured);
    assert!(
        Measurement::new(
            "unknown",
            Some(0),
            MeasurementState::NotMeasured,
            Some("missing".into()),
            0
        )
        .is_err()
    );
    let malformed =
        json!({"name":"unknown","value":0,"state":"unavailable","reason":"offline","age":0});
    assert!(serde_json::from_value::<Measurement<u64>>(malformed).is_err());
    let mut cache = MeasurementCache::default();
    cache.insert("position-1", Measurement::measured("rows", 0));
    assert_eq!(cache.get(&"position-1").unwrap().value(), Some(&0));
    assert!(cache.get(&"position-2").is_none());
    assert!(matches!(
        Status::new(vec![ratio]).verdict,
        Verdict::Unknown { .. }
    ));
}
#[tokio::test(start_paused = true)]
async fn measurement_deadlines_are_independent() {
    let missing = measure(
        "slow",
        std::time::Duration::from_millis(10),
        Box::pin(std::future::pending::<Measurement<u64>>()),
    );
    let measured = measure(
        "fast",
        std::time::Duration::from_millis(10),
        Box::pin(async { Measurement::measured("fast", 7) }),
    );
    let (slow, fast) = tokio::join!(missing, measured);
    assert_eq!(slow.reason(), Some("timed out"));
    assert_eq!(fast.value(), Some(&7));
    assert!(matches!(
        Status::new(vec![slow, fast]).verdict,
        Verdict::Degraded { .. }
    ));
}

#[test]
fn cli_quote_is_interpreted_as_one_exact_argument() {
    for text in [
        "",
        "normal",
        "a b",
        "'double\"quote'",
        "$(printf injected); line\nend",
        "λ",
    ] {
        let script = format!("printf '%s' {}", quote_argument(text));
        let output = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, text.as_bytes());
    }
}

#[test]
fn token_budget_distinguishes_absent_null_and_a_count() {
    for (wire, expected) in [
        (json!({}), command_surface::TokenBudget::Default),
        (
            json!({"budget_tokens":null}),
            command_surface::TokenBudget::Unlimited,
        ),
        (
            json!({"budget_tokens":0}),
            command_surface::TokenBudget::Tokens(0),
        ),
        (
            json!({"budget_tokens":80}),
            command_surface::TokenBudget::Tokens(80),
        ),
    ] {
        let mut request = json!({"operation":"read","arguments":{},"request_id":"r-budget"});
        for (key, value) in wire.as_object().unwrap() {
            request[key] = value.clone();
        }
        let parsed: command_surface::RunnableRequest =
            serde_json::from_value(request.clone()).unwrap();
        assert_eq!(parsed.budget_tokens, expected);
        assert_eq!(serde_json::to_value(parsed).unwrap(), request);
    }
}

/// Payload numbers are read directly into their declared type, including when
/// a product unifies serde_json's arbitrary_precision feature into this crate.
#[test]
fn typed_numeric_answers_deserialize_without_a_value_round_trip() {
    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Pass {
        seconds: f64,
    }
    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Report {
        pass: Pass,
    }
    for seconds in [0.0, 0.125, 4096.5, 16777216.25] {
        for answer in [
            Answer::ok(Report {
                pass: Pass { seconds },
            }),
            Answer::empty(Report {
                pass: Pass { seconds },
            }),
            Answer::degraded(
                Report {
                    pass: Pass { seconds },
                },
                vec!["synthetic source".into()],
            ),
        ] {
            let bytes = serde_json::to_vec(&answer).unwrap();
            assert_eq!(
                serde_json::from_slice::<Answer<Report>>(&bytes).unwrap(),
                answer
            );
            let value = serde_json::to_value(&answer).unwrap();
            assert_eq!(
                serde_json::from_value::<Answer<Report>>(value).unwrap(),
                answer
            );
        }
    }
    let value_first = br#"{"value":{"pass":{"seconds":0.125}},"outcome":"ok"}"#;
    assert_eq!(
        serde_json::from_slice::<Answer<Report>>(value_first)
            .unwrap()
            .value()
            .unwrap()
            .pass
            .seconds,
        0.125
    );
}
