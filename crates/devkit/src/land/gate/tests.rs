use super::*;
use serde_json::json;

#[test]
fn a_green_status_requires_an_exact_verified_result_and_normal_exit() {
    let report = json!({"project":"common","commit":"head","tree":"tree","outcome":"success","verified":true,"signature":"synthetic","lock_sha256":"lock","task_id":42,"job_id":"common-gate_check-abc","digest":format!("sha256:{}","a".repeat(64))});
    let read = |code, data: &Value| parse("common", "head", "tree", code, data);
    assert!(read(Some(0), &report).unwrap().unwrap().digest.is_some());
    for code in [None, Some(1), Some(4)] {
        assert!(read(code, &report).is_err())
    }
    for (field, value) in [
        ("commit", json!("same-tree-different-head")),
        ("tree", json!("other")),
        ("project", json!("foreign")),
        ("signature", Value::Null),
        ("task_id", Value::Null),
        ("job_id", json!(42)),
        ("job_id", json!("bad id")),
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
    let mut report = json!({"project":"common","commit":"head","tree":"tree","outcome":"incomplete","verified":false,"task_id":42,"job_id":"common-gate_check-abc"});
    let interrupted = parse("common", "head", "tree", Some(4), &report).unwrap();
    assert_eq!(
        interrupted.err().unwrap().to_string(),
        "42/common-gate_check-abc"
    );
    for code in [None, Some(0), Some(1)] {
        assert!(parse("common", "head", "tree", code, &report).is_err());
    }
    report["outcome"] = json!("failure");
    assert!(
        parse("common", "head", "tree", Some(4), &report)
            .unwrap()
            .unwrap()
            .digest
            .is_none()
    );
}

#[test]
fn replay_uses_the_gate_object_even_when_checkout_head_differs() {
    let commit = "a".repeat(40);
    let reference = Job::new(42, "check-id").unwrap();
    let mut job = json!({"task_id":42,"job_id":"check-id","project":"common","operation":"gate_check","gate_commit":commit,"head":"b".repeat(40)});
    assert_eq!(replay_commit("common", &reference, &job).unwrap(), commit);
    assert!(replay_commit("other", &reference, &job).is_err());
    let reused = Job::new(42, "different").unwrap();
    assert!(replay_commit("common", &reused, &job).is_err());
    job["operation"] = json!("focused");
    assert!(replay_commit("common", &reference, &job).is_err());
}

#[test]
fn the_status_names_the_exact_scope_even_for_equal_trees() {
    let scope = json!({"base":"b","order":["a","z"],"head":"z","tree":"t","parent":"p"});
    let digest = format!("sha256:{}", "1".repeat(64));
    let expected = description(&digest, &scope);
    assert!(expected.len() <= 140);
    for field in ["base", "order", "head", "tree", "parent"] {
        let mut changed = scope.clone();
        changed[field] = if field == "order" {
            json!(["z", "a"])
        } else {
            json!("other")
        };
        assert_ne!(expected, description(&digest, &changed), "{field}");
    }
}
