use super::*;
use serde_json::json;

#[test]
fn a_green_status_requires_an_exact_verified_receipt_and_normal_exit() {
    let report = json!({"project":"common","commit":"head","tree":"tree","outcome":"success","verified":true,"signature":"synthetic","lock_sha256":"lock","job_id":42,"digest":format!("sha256:{}","a".repeat(64))});
    let read = |code, data: &Value| parse("common", "head", "tree", code, data);
    assert!(read(Some(0), &report).unwrap().digest.is_some());
    for code in [None, Some(1), Some(4)] {
        assert!(read(code, &report).is_err())
    }
    for (field, value) in [
        ("commit", json!("same-tree-different-head")),
        ("tree", json!("other")),
        ("project", json!("foreign")),
        ("signature", Value::Null),
        ("lock_sha256", Value::Null),
        ("verified", json!(false)),
        ("outcome", json!("incomplete")),
        ("digest", json!("bad")),
    ] {
        let mut bad = report.clone();
        bad[field] = value;
        assert!(read(Some(0), &bad).is_err(), "{field}");
    }
}
#[test]
fn interrupted_jobs_do_not_incriminate_a_head() {
    let mut report = json!({"project":"common","commit":"head","tree":"tree","outcome":"incomplete","verified":false,"job_id":42});
    assert!(parse("common", "head", "tree", Some(4), &report).is_err());
    report["outcome"] = json!("failure");
    assert!(
        parse("common", "head", "tree", Some(4), &report)
            .unwrap()
            .digest
            .is_none()
    );
}

#[test]
fn replay_uses_the_gate_object_even_when_checkout_head_differs() {
    let commit = "a".repeat(40);
    let mut job = json!({"project":"common","operation":"gate_check","gate_commit":commit,"head":"b".repeat(40)});
    assert_eq!(replay_commit("common", &job).unwrap(), commit);
    assert!(replay_commit("other", &job).is_err());
    job["operation"] = json!("focused");
    assert!(replay_commit("common", &job).is_err());
}
